"""Preserve queued and interrupted children across the two hosts' shared Work database."""

import json
import sqlite3
import time
from contextlib import closing
from pathlib import Path

import pytest

from session_catalog.children import CHILD_EXECUTION_JOB, ChildSessionManager
from tests.test_rust_host import BINARY, native_session, running
from tests.test_rust_host_child_inspection import add_legacy, legacy_path, work_path
from work_fabric import WorkConflict
from work_fabric.jobs import JobResult
from work_fabric.service import WorkService


def bind_legacy(profile, chat, work):
    legacy_path(profile).parent.mkdir(exist_ok=True, parents=True)
    add_legacy(profile, chat)
    with closing(sqlite3.connect(legacy_path(profile))) as db, db:
        db.execute("DELETE FROM astb_child_handle WHERE child_id!='child_root'")
        db.execute(
            "UPDATE astb_child_handle SET status='queued',result_text='',run_generation=1,"
            "work_job_id='',work_scope_json=?",
            (json.dumps({"chat_id": chat}),),
        )
    children = ChildSessionManager(str(legacy_path(profile)), None, None, work=work)
    return children, children._row("child_root")["work_job_id"]


def native_job(profile, chat, work, priority=100):
    key = "child_private"
    job = work.jobs.create(
        CHILD_EXECUTION_JOB, owner_kind="child", owner_id=key, scope={"chat_id": chat},
        input_manifest={"child_id": key, "generation": 1}, priority=priority,
        max_attempts=1, idempotency_key=f"child:{key}:1",
    )
    schema = Path(__file__).resolve().parents[2] / "rust/runtime/src/children/schema.sql"
    with closing(sqlite3.connect(work_path(profile))) as db, db:
        db.executescript(schema.read_text(encoding="utf-8"))
        db.execute(
            """INSERT INTO runtime_child(child_id,child_chat_id,parent_chat_id,origin_sha256,
            request_sha256,assignment,name,generation,job_id,status,created_at,updated_at)
            VALUES (?,?,?,?,?,?,'fixture',1,?,'queued',1,1)""",
            (key, "childchat_private", chat, "a" * 64, "b" * 64, "{}", job.job_id),
        )
    return job.job_id


def expire(profile, job_id):
    with closing(sqlite3.connect(work_path(profile))) as db, db:
        db.execute(
            "UPDATE work_job SET status='running',attempt=1,lease_owner='fixture',"
            "lease_epoch=1,lease_expires_at=1 WHERE job_id=?", (job_id,),
        )


def evidence(profile, job_id):
    with closing(sqlite3.connect(work_path(profile))) as db:
        row = db.execute("SELECT * FROM work_job WHERE job_id=?", (job_id,)).fetchone()
        events = db.execute(
            "SELECT * FROM work_event WHERE aggregate_id=? ORDER BY sequence", (job_id,),
        ).fetchall()
        assert row and events
        return row, events


@pytest.mark.asyncio
@pytest.mark.parametrize("expired", [False, True])
async def test_python_preserves_native_jobs_and_runs_its_own(tmp_path, monkeypatch, expired):
    invoked = []

    async def handler(self, context):
        invoked.append(context.job.job_id)
        return JobResult()

    monkeypatch.setattr(ChildSessionManager, "_work_handler", handler)
    work = WorkService.open(data_dir=str(tmp_path / "data"))
    native = native_job(tmp_path, "parent", work)
    if expired:
        expire(tmp_path, native)
    before = evidence(tmp_path, native)
    _, legacy = bind_legacy(tmp_path, "parent", work)
    assert work.repository.recover_expired_job_leases() == []
    assert work.jobs.require(native).status == ("running" if expired else "queued")
    with pytest.raises(WorkConflict):
        work.cancel_job(native, reason="wrong host")
    assert await work.scheduler.run_once() == 1
    assert (await work.jobs.wait(legacy, timeout_s=5, poll_interval_s=.01)).status == "succeeded"
    assert invoked == [legacy]
    assert evidence(tmp_path, native) == before
    with closing(sqlite3.connect(work_path(tmp_path))) as db:
        assert db.execute("SELECT status FROM runtime_child").fetchall() == [("queued",)]


@pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
@pytest.mark.parametrize("expired", [False, True])
def test_native_start_preserves_real_python_child_and_advances_own_queue(tmp_path, expired):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
        host.shutdown()
    work = WorkService.open(data_dir=str(tmp_path / "data"))
    children, legacy = bind_legacy(tmp_path, chat, work)
    if expired:
        expire(tmp_path, legacy)
    before = evidence(tmp_path, legacy)
    native = native_job(tmp_path, chat, work, priority=-10)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == chat
            deadline = time.monotonic() + 5
            while not work.jobs.require(native).terminal and time.monotonic() < deadline:
                time.sleep(.02)
            # The deliberately empty native assignment reaches validation, with no provider.
            failed = work.jobs.require(native)
            assert failed.status == "failed" and failed.attempt == 1
        host.shutdown()
    assert evidence(tmp_path, legacy) == before
    assert children._row("child_root")["status"] == "queued"

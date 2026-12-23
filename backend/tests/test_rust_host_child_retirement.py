"""Deleting across a host change must not leave a runnable child in the other queue."""

import sqlite3
import time
from contextlib import closing

import pytest

from session_catalog.children import ChildSessionManager
from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_child_inspection import add_legacy, legacy_path, work_path
from tests.test_rust_host_child_ownership import bind_legacy, evidence, native_job
from tests.test_rust_host_deletion import clean, delete
from work_fabric import WorkConflict
from work_fabric.service import WorkService


def reopen(profile):
    return WorkService.open(data_dir=str(profile / "data"))


@pytest.mark.asyncio
@pytest.mark.parametrize("mixed", [False, True])
async def test_python_delete_cancels_its_own_child_and_preserves_other_work(tmp_path, mixed):
    work = reopen(tmp_path)
    _, legacy = bind_legacy(tmp_path, "parent", work)
    other = work.jobs.create("fixture", scope={"chat_id": "another"})
    if mixed:
        native = native_job(tmp_path, "parent", work)
        before = evidence(tmp_path, native)
    assert await work.delete_chat("parent") == 1
    assert await work.delete_chat("parent") == 0
    assert work.jobs.require(legacy).status == "cancelled"
    assert work.jobs.require(other.job_id) == other
    restored = reopen(tmp_path)
    ChildSessionManager(str(legacy_path(tmp_path)), None, None, work=restored)
    with pytest.raises(WorkConflict, match="chat retired"):
        restored.jobs.create("fixture", scope={"chat_id": "parent"})
    assert restored.repository.lease_next_job("owner").job_id == other.job_id
    assert restored.repository.lease_next_job("owner") is None
    if mixed:
        assert evidence(tmp_path, native) == before


def test_reopen_skips_retired_ancestor_and_keeps_unrelated_child(tmp_path):
    work = reopen(tmp_path)
    legacy_path(tmp_path).parent.mkdir(parents=True, exist_ok=True)
    add_legacy(tmp_path, "parent")
    with closing(sqlite3.connect(legacy_path(tmp_path))) as db, db:
        db.execute("UPDATE astb_child_handle SET status='queued',result_text='',run_generation=1")
    manager = ChildSessionManager(str(legacy_path(tmp_path)), None, None, work=work)
    held = [manager._row(key)["work_job_id"] for key in ("child_root", "child_leaf")]
    other = manager._row("child_elsewhere")["work_job_id"]
    before = [evidence(tmp_path, key) for key in held]
    with closing(sqlite3.connect(work_path(tmp_path))) as db, db:
        db.execute("INSERT INTO work_retired_chat VALUES('parent',1)")
    restored = reopen(tmp_path)
    ChildSessionManager(str(legacy_path(tmp_path)), None, None, work=restored)
    assert restored.repository.lease_next_job("owner").job_id == other
    assert restored.repository.lease_next_job("owner") is None
    assert [evidence(tmp_path, key) for key in held] == before


@pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
def test_native_deletion_keeps_legacy_child_inert_after_both_restarts(tmp_path):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
        host.shutdown()
    work = reopen(tmp_path)
    _, legacy = bind_legacy(tmp_path, chat, work)
    native = native_job(tmp_path, chat, work)
    with closing(sqlite3.connect(work_path(tmp_path))) as db, db:
        db.execute("UPDATE work_job SET available_at=? WHERE chat_id=?", (time.time() + 600, chat))
    before = evidence(tmp_path, legacy)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == chat
            assert not delete(ws, chat)["cleanup_pending"]
            replacement = frame(ws, "chat:session")["session"]["id"]
            assert replacement != chat
        host.shutdown()
    clean(tmp_path, chat, "childchat_private")
    assert work.jobs.require(native).status == "cancelled"
    assert chat in work.repository.retired_chats()
    assert evidence(tmp_path, legacy) == before
    restored = reopen(tmp_path)
    ChildSessionManager(str(legacy_path(tmp_path)), None, None, work=restored)
    assert restored.repository.lease_next_job("owner", now=time.time() + 3600) is None
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == replacement
        host.shutdown()
    assert evidence(tmp_path, legacy) == before

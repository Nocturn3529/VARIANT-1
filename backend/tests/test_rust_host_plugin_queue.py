"""Review only prior Python package requests in disposable chat work queues."""

from contextlib import closing
import json
import re
import sqlite3
import time

import pytest

from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_extensions import command, JOB, NATIVE_JOB
from tests.test_rust_host_plugin_review import review, saved
from tests.test_rust_host_windows import moved, open_window, pinned, read
from work_fabric.service import WorkService


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
SCHEMA = "variant1.plugin-queue.v1"


@pytest.fixture
def previous(tmp_path):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
        host.shutdown()
    return chat, WorkService.open(data_dir=str(tmp_path / "data"))


def add(previous, name, *, kind=JOB, scope=None, owner=None, **overrides):
    chat, work = previous
    manifest = {"schema": "variant1.extension-package-request.v2", "action": "install",
                "source": "/private/not-a-package", "package_id": "example.queued",
                "version": "1.0.0", "activate": True, "chat_id": chat, **overrides}
    return work.jobs.create(
        kind, job_id=name, scope=scope if scope is not None else {"chat_id": chat},
        owner_kind="extension", owner_id=owner or manifest["package_id"] or chat,
        idempotency_key=name, input_manifest=manifest, max_attempts=1,
        available_at=time.time() + 3600 if kind == NATIVE_JOB else time.time(),
    )


def queued(ws, chat, request="queue", **kw):
    receipt = command(ws, "review-queued", request, chat_id=chat, **kw)
    if kw.get("reject"):
        assert receipt["reason_code"] == "ReviewRequired"
        return
    assert set(receipt) == {"schema", "items", "review_id", "remaining_ms", "more"}
    assert receipt["schema"] == SCHEMA and type(receipt["more"]) is bool
    assert re.fullmatch(r"[a-f0-9]{32}", receipt["review_id"])
    assert 0 < receipt["remaining_ms"] <= 120000
    assert "/private/" not in json.dumps(receipt)
    return receipt


def cancel(ws, chat, proof, request, *, reject=False, **extra):
    message = {"item": proof["items"][0], "review_id": proof["review_id"],
               "approved": True, **extra}
    result = command(ws, "cancel-queued", request, chat_id=chat, reject=reject, **message)
    if reject:
        assert result["reason_code"] == "ReviewRequired"
    else:
        assert result == {"schema": SCHEMA, "review_id": proof["review_id"],
                          "item": message["item"], "cancelled": message["approved"]}


def test_cancel_one_previous_package_preserves_native_requests_catalog_and_receipts(tmp_path, previous):
    chat, work = previous
    add(previous, "selected")
    add(previous, "native", kind=NATIVE_JOB)
    add(previous, "global", scope={})
    add(previous, "narrow", scope={"chat_id": chat, "goal_id": "other"})
    add(previous, "owner", owner="elsewhere")
    add(previous, "other", scope={"chat_id": "other"}, chat_id="other")
    add(previous, "mismatch", chat_id="other")
    add(previous, "extra", surface="other")
    add(previous, "untrusted", package_id="a/private/path")
    pristine = saved(tmp_path)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert frame(ws, "hello")["plugin_queue"] is True
            read(ws, chat, True)
            proof = queued(ws, chat)
            assert proof["more"] is False
            item, = proof["items"]
            assert re.fullmatch(r"[a-f0-9]{64}", item["digest"])
            assert item == {"job_id": "selected", "action": "install", "activate": True,
                            "package_id": "example.queued", "version": "1.0.0",
                            "status": "queued", "digest": item["digest"]}
            cancel(ws, chat, proof, "commit")
            cancel(ws, chat, proof, "repeat", reject=True)
            assert queued(ws, chat, "empty")["items"] == []
        host.shutdown()
    assert saved(tmp_path) == pristine
    job = work.jobs.require("selected")
    assert job.status == "cancelled" and job.revision == 2 and job.attempt == 0
    with closing(sqlite3.connect(tmp_path / "data/work/work.sqlite3")) as db:
        assert db.execute("SELECT event_type FROM work_event WHERE aggregate_kind='job' AND "
                          "aggregate_id='selected' ORDER BY sequence").fetchall() == [
            ("job.created",), ("job.cancelled",),
        ]
        assert db.execute("SELECT count(*) FROM work_job WHERE status='queued' AND revision=1 "
                          "AND attempt=0").fetchone() == (8,)


def test_plugin_queue_proof_is_consumed_and_bound_to_the_reviewing_view(tmp_path, previous):
    chat, work = previous
    add(previous, "pending", version="", package_id="")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as other:
            assert native_session(ws) == native_session(other) == chat
            proof = queued(ws, chat)
            cancel(other, chat, proof, "copy", reject=True)
            with host.ws(pinned(chat)) as window:
                frame(window, "hello", plugin_queue=False)
                queued(window, chat, reject=True)
                cancel(window, chat, proof, "detached", reject=True)
            cancel(ws, chat, proof, "decline", approved=False)
            cancel(ws, chat, proof, "repeat", reject=True)
            item = proof["items"][0]
            for n, changes in enumerate(({"item": {**item, "activate": False}},
                                         {"item": {**item, "job_id": "other"}},
                                         {"approved": 1}, {"source": "/private/other"},
                                         {"review_id": "0" * 32})):
                fresh = queued(ws, chat, f"read-{n}")
                cancel(ws, chat, fresh, f"reject-{n}", reject=True, **changes)
                cancel(ws, chat, fresh, f"spent-{n}", reject=True)
            fresh = queued(ws, chat, "before-read")
            review(ws, chat)
            cancel(ws, chat, fresh, "superseded", reject=True)
            fresh = queued(ws, chat, "before-move")
            with host.ws(pinned(chat, view_handoff=1)) as window:
                key = open_window(window, chat)
                moved(ws, window, chat, key)
                moved(window, ws, chat, key, "return", "docked")
                read(ws, chat, True)
                cancel(ws, chat, fresh, "after-move", reject=True)
        host.shutdown()
    with running(tmp_path, mode="native-trial") as host:
        with host.ws() as ws:
            frame(ws, "hello", plugin_queue=False)
            read(ws, chat, True)
            queued(ws, chat, reject=True)
            cancel(ws, chat, proof, "trial", reject=True)
        host.shutdown()
    assert work.jobs.require("pending").status == "queued"


def test_queued_extension_rechecks_hidden_source_and_competing_cancellation(tmp_path, previous):
    chat, work = previous
    add(previous, "changed")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as other:
            assert native_session(ws) == native_session(other) == chat
            proof = queued(ws, chat)
            with closing(sqlite3.connect(tmp_path / "data/work/work.sqlite3")) as db, db:
                assert db.execute("UPDATE work_job SET input_manifest_json=json_set(input_manifest_json,"
                                  "'$.source','/private/changed') WHERE job_id='changed'").rowcount == 1
            cancel(ws, chat, proof, "stale", reject=True)
            assert work.jobs.require("changed").status == "queued"
            fresh = queued(ws, chat, "again")
            assert fresh["items"][0]["digest"] != proof["items"][0]["digest"]
            concurrent = queued(other, chat)
            cancel(other, chat, concurrent, "first")
            cancel(ws, chat, fresh, "second", reject=True)
        host.shutdown()
    assert work.jobs.require("changed").revision == 2


def test_plugin_queue_rejects_jobs_with_attempt_or_progress_and_limits_each_review(tmp_path, previous):
    chat, work = previous
    for key in ("attempt", "received", "heartbeat", "progress", "lease"):
        add(previous, key)
    with closing(sqlite3.connect(tmp_path / "data/work/work.sqlite3")) as db, db:
        db.execute("UPDATE work_job SET attempt=1 WHERE job_id='attempt'")
        db.execute("UPDATE work_job SET started_at=1 WHERE job_id='received'")
        db.execute("UPDATE work_job SET heartbeat_at=1 WHERE job_id='heartbeat'")
        db.execute("UPDATE work_job SET progress_json='{\"phase\":\"active\"}' WHERE job_id='progress'")
        db.execute("UPDATE work_job SET lease_epoch=1 WHERE job_id='lease'")
    for n in range(33):
        add(previous, f"ok_{n:02}", action="rollback", activate=False)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == chat
            proof = queued(ws, chat)
            assert len(proof["items"]) == 32 and proof["more"] is True
            assert all(item["job_id"].startswith("ok_") for item in proof["items"])
            cancel(ws, chat, proof, "next")
            page = queued(ws, chat, "again")
            assert len(page["items"]) == 32 and page["more"] is False
        host.shutdown()
    assert work.jobs.require("attempt").attempt == 1

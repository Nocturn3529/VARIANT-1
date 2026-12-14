"""Exercise interrupted final writes with disposable stores and a loopback model."""

import json
import re
import sqlite3
from contextlib import closing, contextmanager

import pytest

from tests.test_rust_host import BINARY, frame, native_session, provider, running, submit


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")
TRANSCRIPT = "data/conversations/conversations.sqlite3"
LEDGER = "data/astb/astb.sqlite3"
FIELDS = ("session_id", "task_id", "ticket_id", "admission_id", "checkpoint_id")


@contextmanager
def interrupted_host(root, phase):
    if phase == "awaiting_transcript":
        with running(root, mode="native") as setup:
            setup.shutdown()
        with closing(sqlite3.connect(root / TRANSCRIPT)) as db:
            db.execute("""CREATE TRIGGER fixture_loss BEFORE INSERT ON conversation_node
                WHEN NEW.role='assistant' AND json_type(NEW.metadata_json,'$.receipt')='object'
                BEGIN SELECT RAISE(ABORT,'fixture'); END""")
        try:
            with running(root, mode="native") as host:
                yield host
        finally:
            with closing(sqlite3.connect(root / TRANSCRIPT)) as db:
                db.execute("DROP TRIGGER fixture_loss")
    else:
        with running(root, mode="native") as host, closing(sqlite3.connect(root / LEDGER)) as db:
            db.execute("""CREATE TRIGGER fixture_loss BEFORE INSERT ON astb_run_settlement
                         BEGIN SELECT RAISE(ABORT,'fixture'); END""")
            try:
                yield host
            finally:
                db.execute("DROP TRIGGER fixture_loss")


def interrupt(ws, sid, ticket="one"):
    submit(ws, sid, ticket, "perform once")
    start = frame(ws, "start", session_id=sid, ticket_id=ticket)
    done = frame(ws, "done", run_id=start["run_id"], durable=False)
    assert done["receipt"]["status"] == "unknown"
    frame(ws, "activity", run_id=start["run_id"], event="run:settlement_unknown")
    return start


def read_task(ws, sid, req="check"):
    ws.send(json.dumps({"type": "chat:recovery:get", "request_id": req, "session_id": sid, "client_id": "reader"}))
    return frame(ws, "chat:recovery", request_id=req, session_id=sid, client_id="reader")["task"]


def resume(ws, task, req, expected="chat:rejected", **changes):
    identity = {k: task[k] for k in FIELDS}
    message = {"type": "chat", "text": "", "resume": True, "client_id": "fresh-client",
               "request_id": req, "confirmed": True, **identity, **changes}
    ws.send(json.dumps(message))
    return frame(ws, expected, **{k: message[k] for k in (*FIELDS, "request_id", "client_id")})


@pytest.mark.parametrize("phase", ["awaiting_transcript", "awaiting_settlement"])
def test_restore_original_answer_after_restart_without_provider_or_effect_replay(tmp_path, provider, phase):
    effect = tmp_path / "count"
    provider.tool = {"category": "build", "code": f"""
from pathlib import Path
with Path({str(effect)!r}).open("a") as out:
    out.write("1")
"""}
    with interrupted_host(tmp_path, phase) as host:
        with host.ws() as ws:
            sid = native_session(ws)
            start = interrupt(ws, sid)
            before = read_task(ws, sid)
            assert before and before["task_id"] == start["run_id"] and before["status"] == phase, before
            assert len(provider.calls) == 2 and effect.read_text() == "1"
            submit(ws, sid, "one", "perform once")
            assert frame(ws, "chat:execution", ticket_id="one")["submission"]["status"] == "unknown"
            submit(ws, sid, "other", "do not overwrite")
            frame(ws, "chat:rejected", ticket_id="other", error="transcript_commit_required")
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            task = frame(ws, "orphaned_task", session_id=sid)
            assert task["schema"] == "variant1.reply-recovery.v1" and task["kind"] == "finish_reply"
            assert task["task_id"] == start["run_id"] and task["ticket_id"] == "one"
            assert task["status"] == phase and task["updated_at"] > 0
            assert task["admission_id"] == start["admission_id"]
            assert re.fullmatch("[0-9a-f]{64}", task["checkpoint_id"])
            assert not any(s in json.dumps(task) for s in ("Answer from", "perform once", str(effect)))
            assert resume(ws, before, "expired")["error"] == "resume_unavailable"
            assert resume(ws, task, "edit", text="replay")["error"] == "resume_unavailable"
            assert resume(ws, task, "wrong", ticket_id="other")["error"] == "resume_unavailable"
            assert resume(ws, task, "denied", confirmed=False)["error"] == "resume_unavailable"
            with host.ws() as second:
                assert native_session(second) == sid
                assert resume(second, task, "foreign")["error"] == "resume_unavailable"
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
                frame(detached, "hello")
                assert read_task(detached, sid) is None
                assert resume(detached, task, "detached")["error"] == "resume_unavailable"
            result = resume(ws, task, "approved", "chat:recovered")
            assert result["settled"] is True
            assert resume(ws, task, "duplicate")["error"] == "resume_unavailable"
            assert read_task(ws, sid) is None
            submit(ws, sid, "one", "perform once")
            report = frame(ws, "chat:execution", ticket_id="one")["submission"]
            assert report["status"] == "settled" and report["run_id"] == start["run_id"]
            assert report["settlement"]["receipt"]["llm_calls"] == 2
            ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
            session = frame(ws, "chat:session")["session"]
            assert session["last_run_receipt"]["settled"] is True
            assert [m["text"] for m in session["messages"]] == ["perform once", "Answer from test-A"]
        host.shutdown()
    with closing(sqlite3.connect(tmp_path / LEDGER)) as db:
        for table in ("astb_run_settlement", "astb_budget_charge", "astb_outer_tool_call"):
            assert db.execute(f"SELECT count(*) FROM {table} WHERE run_id=?", (start["run_id"],)).fetchone() == (1,)
        assert db.execute("SELECT count(*) FROM native_reply_checkpoint").fetchone() == (0,)
    assert effect.read_text() == "1" and len(provider.calls) == 2


def test_recovery_retry_requires_fresh_review_of_the_new_boundary(tmp_path, provider):
    with interrupted_host(tmp_path, "awaiting_transcript") as host, host.ws() as ws:
        sid = native_session(ws)
        interrupt(ws, sid)
    with interrupted_host(tmp_path, "awaiting_settlement") as host, host.ws() as ws:
        assert native_session(ws) == sid
        notice = frame(ws, "orphaned_task", session_id=sid)
        task = read_task(ws, sid)
        assert notice["checkpoint_id"] != task["checkpoint_id"]
        assert resume(ws, notice, "stale")["error"] == "resume_unavailable"
        assert resume(ws, task, "first")["error"] == "recovery_failed"
        assert resume(ws, task, "consumed")["error"] == "resume_unavailable"
        updated = read_task(ws, sid)
        assert updated["status"] == "awaiting_settlement"
        assert updated["task_id"] == task["task_id"] and updated["checkpoint_id"] != task["checkpoint_id"]
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        retry = read_task(ws, sid)
        assert resume(ws, retry, "finish", "chat:recovered")["settled"] is True
        assert len(provider.calls) == 1
    with closing(sqlite3.connect(tmp_path / TRANSCRIPT)) as db:
        assert db.execute("SELECT count(*) FROM conversation_node WHERE role='assistant'").fetchone() == (1,)


@pytest.mark.parametrize("failure", ["proof", "effect", "cursor"])
def test_checkpoint_change_invalidates_issued_review(tmp_path, provider, failure):
    with interrupted_host(tmp_path, "awaiting_transcript") as host, host.ws() as ws:
        sid = native_session(ws)
        start = interrupt(ws, sid)
    if failure == "cursor":
        with closing(sqlite3.connect(tmp_path / TRANSCRIPT)) as db, db:
            db.execute("UPDATE conversation_branch SET version=version+1 WHERE runtime_chat_id=?", (sid,))
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        task = read_task(ws, sid)
        if failure != "cursor":
            assert task
            with closing(sqlite3.connect(tmp_path / LEDGER)) as db, db:
                if failure == "proof":
                    db.execute("UPDATE native_reply_checkpoint SET payload_sha256=? WHERE chat_id=?", ("0" * 64, sid))
                else:
                    db.execute("""INSERT INTO astb_outer_tool_call
                        (chat_id,run_id,call_id,tool_name,request_fingerprint,state,created_at,updated_at)
                        VALUES(?,?,'unexpected','ipython','fixture','unknown_effect',1,2)""", (sid, start["run_id"]))
            assert resume(ws, task, "changed")["error"] == "recovery_failed"
        assert read_task(ws, sid, "after") is None
        assert len(provider.calls) == 1
    with closing(sqlite3.connect(tmp_path / TRANSCRIPT)) as db:
        assert db.execute("SELECT count(*) FROM conversation_node WHERE role='assistant'").fetchone() == (0,)


def test_pending_follow_up_survives_python_startup_before_native_recovery(tmp_path, provider):
    import asyncio
    from types import SimpleNamespace

    import host_orphan
    from chat_sessions import build_chat_sessions
    from chat_turn_plan import NATIVE_REPLY_PENDING, TranscriptCommitRequired, transcript_guard
    from session_runtime import SessionRuntimeRegistry, SessionRuntimeRepository
    from tests.test_rust_host_input import queue

    with interrupted_host(tmp_path, "awaiting_transcript") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "root", "hold")
        start = frame(ws, "start", ticket_id="root")
        assert provider.hold.wait(3)
        try:
            queue(ws, sid, start, "later", "follow_up")
        finally:
            provider.release.set()
        frame(ws, "done", run_id=start["run_id"], durable=False)
        frame(ws, "activity", run_id=start["run_id"], event="run:settlement_unknown")
        notice = read_task(ws, sid)
        assert notice["ticket_id"] == "later" and notice["task_id"] == start["run_id"]
    # Simulate loss after staging, before the old process could quarantine the two input tickets.
    with closing(sqlite3.connect(tmp_path / LEDGER)) as db, db:
        db.execute("UPDATE astb_input_ticket SET state='running',completed_at=NULL,error='' WHERE chat_id=?", (sid,))
    sessions = build_chat_sessions(path=str(tmp_path / TRANSCRIPT))
    registry = SessionRuntimeRegistry(SessionRuntimeRepository(str(tmp_path / LEDGER)))
    asyncio.run(registry.startup_reconcile(sessions))
    runtime = SimpleNamespace(sessions=sessions, session_runtimes=registry)
    app = SimpleNamespace(require_runtime=lambda: runtime)
    service = SimpleNamespace(snapshot_resume_state=lambda chat: host_orphan.snapshot_resume_state(app, chat))
    assert service.snapshot_resume_state(sid) == (None, NATIVE_REPLY_PENDING)
    with pytest.raises(TranscriptCommitRequired):
        transcript_guard(service)(sid)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        task = read_task(ws, sid)
        assert task["ticket_id"] == "later"
        assert resume(ws, task, "approve", "chat:recovered")["settled"] is True
        submit(ws, sid, "root", "hold")
        assert frame(ws, "chat:execution", ticket_id="root")["submission"]["status"] == "settled"
        assert len(provider.calls) == 2
    assert registry.repository.native_reply_owner(sid) is None

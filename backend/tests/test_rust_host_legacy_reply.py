"""Preserve an interrupted Python reply when a user changes hosts."""

import json
import sqlite3
from contextlib import closing

import pytest

from tests.test_rust_host import BINARY, frame, native_session, provider, running, submit
from tests.test_rust_host_goal_handoff import open_chat
from tests.test_rust_host_reply_recovery import LEDGER, TRANSCRIPT, read_task, resume

pytestmark = pytest.mark.skipif(not BINARY, reason="requires a Rust host executable")


def saved(profile, provider, *, preceding=False):
    with running(profile, mode="adapter") as host, host.ws() as ws:
        sid = open_chat(ws)
        if preceding:
            submit(ws, sid, "previous", "a previous message")
            earlier = frame(ws, "start", ticket_id="previous")
            frame(ws, "run:settled", run_id=earlier["run_id"])
        with closing(sqlite3.connect(profile / TRANSCRIPT)) as db:
            db.execute("""CREATE TRIGGER transcript_fixture BEFORE INSERT ON conversation_node
                       WHEN NEW.role='assistant' BEGIN SELECT RAISE(ABORT,'local_write_failure'); END""")
            try:
                submit(ws, sid, "saved", "answer once Ω")
                start = frame(ws, "start", ticket_id="saved")
                done = frame(ws, "done", run_id=start["run_id"])
                assert not done["durable"] and done["text"] == "Answer from test-A"
            finally:
                db.execute("DROP TRIGGER transcript_fixture")
        host.shutdown()
    assert len(provider.calls) == 1 + int(preceding) + int(bool(provider.tool))
    return sid, start


def immutable(profile):
    with closing(sqlite3.connect(profile / LEDGER)) as db:
        ticket = db.execute("SELECT * FROM astb_input_ticket WHERE ticket_id='saved'").fetchone()
        assert ticket and db.execute("SELECT state FROM astb_input_ticket WHERE ticket_id='saved'").fetchone() == (
            "transcript_failed",
        )
        return ticket, tuple(tuple(db.execute(f"SELECT * FROM {table} ORDER BY rowid")) for table in (
            "astb_run_settlement", "astb_budget_charge", "astb_budget_event"
        ))


def transcript(profile):
    with closing(sqlite3.connect(profile / TRANSCRIPT)) as db:
        return list(db.execute("SELECT role,content_text FROM conversation_node ORDER BY created_at,rowid"))


@pytest.mark.parametrize("preceding", [False, True])
def test_completed_python_answer_is_not_repeated(tmp_path, provider, preceding):
    sid, prior = saved(tmp_path, provider, preceding=preceding)
    first = transcript(tmp_path)
    original = immutable(tmp_path)
    assert len(first) == 2 * int(preceding)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        task = read_task(ws, sid)
        assert task and task["task_id"] == prior["run_id"] and task["ticket_id"] == "saved"
        assert task["status"] == "awaiting_transcript" and task["admission_id"] == prior["admission_id"]
        assert "Answer from" not in json.dumps(task) and "answer once" not in json.dumps(task)
        submit(ws, sid, "blocked", "a different request")
        blocked = frame(ws, "chat:rejected", ticket_id="blocked", error="legacy_transcript_commit_required")
        assert "Finish saving" in blocked["text"] and "usual profile" in blocked["text"]
        assert len(provider.calls) == 1 + int(preceding)
        with host.ws() as other:
            assert native_session(other) == sid
            assert resume(other, task, "unrelated")["error"] == "resume_unavailable"
        assert resume(ws, task, "decline", confirmed=False)["error"] == "resume_unavailable"
        ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
        assert len(frame(ws, "chat:session")["session"]["messages"]) == len(first)
        fresh = read_task(ws, sid)
        assert fresh["checkpoint_id"] != task["checkpoint_id"]
        assert resume(ws, task, "expired")["error"] == "resume_unavailable"
        assert resume(ws, fresh, "finish", "chat:recovered")["settled"] is True
        assert resume(ws, fresh, "repeat")["error"] == "resume_unavailable"
        assert read_task(ws, sid) is None
        host.shutdown()
    restored = first + [("user", "answer once Ω"), ("assistant", "Answer from test-A")]
    assert transcript(tmp_path) == restored
    assert original == immutable(tmp_path)
    assert len(provider.calls) == 1 + int(preceding)
    with running(tmp_path, mode="adapter") as host, host.ws() as ws:
        assert open_chat(ws) == sid
        assert transcript(tmp_path) == restored and immutable(tmp_path) == original
        submit(ws, sid, "following", "after recovery")
        response = json.loads(ws.recv(timeout=7))
        while response["type"] not in ("start", "chat:rejected", "error"):
            response = json.loads(ws.recv(timeout=7))
        assert response["type"] == "start", response.get("error")
        frame(ws, "run:settled", run_id=response["run_id"], status="ok")
        assert len(provider.calls) == 2 + int(preceding)
        assert [item["content"] for item in provider.calls[-1]["messages"]
                if item["role"] == "assistant"] == ["Answer from test-A"] * (1 + int(preceding))
        host.shutdown()


def test_second_commit_failure_rolls_back_the_whole_pair(tmp_path, provider):
    sid, _ = saved(tmp_path, provider)
    original = immutable(tmp_path)
    with closing(sqlite3.connect(tmp_path / TRANSCRIPT)) as db:
        db.execute("""CREATE TRIGGER repeat_failure BEFORE INSERT ON conversation_node
                   WHEN NEW.role='assistant' BEGIN SELECT RAISE(ABORT,'disk_unavailable'); END""")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        task = read_task(ws, sid)
        assert resume(ws, task, "fail")["error"] == "recovery_failed"
        assert resume(ws, task, "repeat")["error"] == "resume_unavailable"
        host.shutdown()
    assert not transcript(tmp_path) and immutable(tmp_path) == original
    with closing(sqlite3.connect(tmp_path / TRANSCRIPT)) as db:
        db.execute("DROP TRIGGER repeat_failure")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        assert resume(ws, task, "stale")["error"] == "resume_unavailable"
        assert resume(ws, read_task(ws, sid), "fresh", "chat:recovered")["settled"]
        host.shutdown()
    assert transcript(tmp_path) == [("user", "answer once Ω"), ("assistant", "Answer from test-A")]
    assert immutable(tmp_path) == original and len(provider.calls) == 1


@pytest.mark.parametrize(("name", "statement"), [
    ("fingerprint", "UPDATE astb_input_ticket SET submission_fingerprint='changed' WHERE ticket_id='saved'"),
    ("charge", "UPDATE astb_budget_charge SET usage_json='{}'"),
    ("event", "UPDATE astb_budget_event SET usage_json='{}'"),
    ("reply", "UPDATE astb_run_settlement SET final_reply='different text'"),
    ("truncated", "UPDATE astb_run_settlement SET reply_truncated=1"),
    ("authority", "UPDATE astb_chat_runtime SET mutation_authority_revision=mutation_authority_revision+1"),
    ("owner", "UPDATE chat_thread_ref SET deleted_at=1"),
])
def test_partial_or_unconfirmed_evidence_keeps_previous_host_recovery(tmp_path, provider, name, statement):
    sid, _ = saved(tmp_path, provider)
    with closing(sqlite3.connect(tmp_path / LEDGER)) as db:
        assert db.execute(statement).rowcount == 1
        db.commit()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        assert read_task(ws, sid) is None, name
        if name != "owner":
            submit(ws, sid, "blocked", "do not replay")
            frame(ws, "chat:rejected", ticket_id="blocked", error="legacy_transcript_commit_required")
        host.shutdown()
    assert not transcript(tmp_path) and len(provider.calls) == 1


def test_recheck_the_exact_review_before_any_write(tmp_path, provider):
    sid, prior = saved(tmp_path, provider)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        task = read_task(ws, sid)
        assert task["task_id"] == prior["run_id"]
        with closing(sqlite3.connect(tmp_path / LEDGER)) as db:
            assert db.execute("UPDATE astb_budget_event SET usage_json='{}'").rowcount == 1
            db.commit()
        assert resume(ws, task, "changed")["error"] == "recovery_failed"
        assert read_task(ws, sid) is None
        host.shutdown()
    assert not transcript(tmp_path) and len(provider.calls) == 1


def test_do_not_overwrite_a_changed_prefix(tmp_path, provider):
    sid, _ = saved(tmp_path, provider, preceding=True)
    with closing(sqlite3.connect(tmp_path / TRANSCRIPT)) as db:
        assert db.execute("""UPDATE conversation_branch SET head_node_id=
                          (SELECT node_id FROM conversation_node WHERE role='user'),version=version+1""").rowcount == 1
        db.commit()
    first = transcript(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        assert not read_task(ws, sid)
        host.shutdown()
    assert transcript(tmp_path) == first and len(provider.calls) == 2


def test_no_offer_or_replay_for_a_python_turn_with_a_tool(tmp_path, provider):
    marker = tmp_path / "test-count"
    provider.tool = {"category": "build", "code": f"""from pathlib import Path
with Path({str(marker)!r}).open('a') as f:
    f.write("x")
"""}
    sid, _ = saved(tmp_path, provider)
    assert marker.read_text() == "x"
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        assert read_task(ws, sid) is None
        submit(ws, sid, "blocked", "a follow-up")
        frame(ws, "chat:rejected", ticket_id="blocked", error="legacy_transcript_commit_required")
        host.shutdown()
    assert not transcript(tmp_path) and len(provider.calls) == 2
    assert marker.read_text() == "x"


def test_python_keeps_protecting_a_reply_that_is_no_longer_on_the_branch(tmp_path, provider):
    sid, _ = saved(tmp_path, provider)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        assert resume(ws, read_task(ws, sid), "store", "chat:recovered")["settled"]
        host.shutdown()
    with closing(sqlite3.connect(tmp_path / TRANSCRIPT)) as db:
        assert db.execute("""UPDATE conversation_branch SET head_node_id=
                          (SELECT node_id FROM conversation_node WHERE role='user'),version=version+1""").rowcount == 1
        db.commit()
    with running(tmp_path, mode="adapter") as host, host.ws() as ws:
        assert open_chat(ws) == sid
        submit(ws, sid, "fork", "a different message")
        frame(ws, "chat:rejected", ticket_id="fork", error="transcript_commit_required")
        assert len(provider.calls) == 1
        host.shutdown()

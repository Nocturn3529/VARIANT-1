"""An interrupted Python request cannot outrank later committed Rust chat history."""

from contextlib import closing
import json
import sqlite3

import psutil
import pytest

from tests.test_rust_host import BINARY, adapter_child, frame, native_session, provider, running, submit
from tests.test_rust_host_goal_handoff import open_chat
from tests.test_rust_host_input import send
from tests.test_rust_host_legacy_reply import transcript
from tests.test_rust_host_reply_recovery import LEDGER
from tests.test_rust_host_profile_handoff import review

def test_only_a_different_run_on_the_current_chat_can_advance_the_head(tmp_path):
    from chat_sessions import build_chat_sessions

    sessions = build_chat_sessions(path=str(tmp_path / "conversations.sqlite3"))
    first = sessions.create_session()
    second = sessions.create_session()
    answer = [
        {"role": "user", "text": "what happened?"},
        {"role": "assistant", "text": "finished", "run_id": "latest"},
    ]
    sessions.append_messages(second, answer)
    assert not sessions.has_later_turn(first, "interrupted", 1)
    sessions.append_messages(first, answer)
    assert sessions.has_later_turn(first, "interrupted", 1)
    assert not sessions.has_later_turn(first, "latest", 1)
    assert not sessions.has_later_turn(first, "interrupted", 1e12)


def immutable(profile):
    with closing(sqlite3.connect(profile / LEDGER)) as db:
        return [list(db.execute(f"SELECT * FROM {table} ORDER BY rowid")) for table in (
            "astb_input_ticket", "astb_run_settlement", "astb_budget_event", "astb_budget_charge"
        )]


def interrupted(profile, provider):
    with running(profile, mode="adapter") as host, host.ws() as ws:
        sid = open_chat(ws)
        submit(ws, sid, "held", "hold")
        run = frame(ws, "start", ticket_id="held")["run_id"]
        try:
            assert provider.hold.wait(5)
            adapter, = [p for p in psutil.Process(host.proc.pid).children() if adapter_child(p)]
            adapter.kill()
            assert host.proc.wait(timeout=12) != 0
        finally:
            provider.release.set()
    return sid, run


@pytest.mark.skipif(not BINARY, reason="requires a Rust host executable")
@pytest.mark.parametrize("advance", ["none", "saved", "missing", "command"])
def test_later_native_reply_excludes_earlier_python_run(tmp_path, provider, advance):
    sid, run = interrupted(tmp_path, provider)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        assert len(provider.calls) == 1
        if advance != "none":
            review(ws, sid, 1)
            with closing(sqlite3.connect(tmp_path / "data/agent/snapshots.sqlite3")) as db:
                if advance == "missing":
                    db.execute("CREATE TRIGGER missing BEFORE INSERT ON agent_snapshots "
                               "BEGIN SELECT RAISE(ABORT,'unavailable'); END")
                try:
                    submit(ws, sid, "current", "/remember" if advance == "command" else "new request")
                    frame(ws, "run:settled", status="ok")
                finally:
                    if advance == "missing":
                        db.execute("DROP TRIGGER missing")
        host.shutdown()
    prior = transcript(tmp_path), immutable(tmp_path)
    with running(tmp_path, mode="adapter") as host, host.ws() as ws:
        notice = frame(ws, "hello")["orphaned_task"]
        assert len(provider.calls) == 1 + int(advance in {"saved", "missing"})
        if advance != "none":
            assert notice is None
            if advance in {"command", "missing"}:
                send(ws, sid, "chat:runtime:get", "review", id=sid)
                runtime = frame(ws, "chat:runtime", request_id="review")["runtime"]
                if runtime.get("native_handoff_required"):
                    action = runtime["native_handoff"]
                    ws.send(json.dumps({
                        "type": "chat:runtime:action", "request_id": "restore", "action": "recover_native_handoff",
                        "id": sid, "confirm": True, "expected_native_clear_nonce": action["clear_nonce"],
                        "expected_release_id": action["catalog_release_id"],
                        "expected_runtime_version": action["runtime_version"],
                    }))
                    frame(ws, "chat:runtime:action:done", request_id="restore")
                send(ws, sid, "chat", "composer", resume=True, text="")
                frame(ws, "chat:rejected", request_id="composer", error="recovery_superseded")
                for request, fields in [("explicit", {"resume": True, "text": ""}), ("alias", {"text": "continue"})]:
                    send(ws, sid, "chat", request, ticket_id=request, **fields)
                    frame(ws, "chat:rejected", request_id=request, ticket_id=request, error="recovery_superseded")
        else:
            assert notice["session_id"] == sid and notice["task_id"]
            assert notice["goal"] == "hold"
        host.shutdown()
    assert len(provider.calls) == 1 + int(advance in {"saved", "missing"})
    assert (transcript(tmp_path), immutable(tmp_path)) == prior
    with closing(sqlite3.connect(tmp_path / LEDGER)) as db:
        assert not db.execute("SELECT 1 FROM astb_input_ticket WHERE ticket_id IN ('explicit','alias')").fetchone()
        assert db.execute("SELECT run_id FROM astb_input_ticket WHERE ticket_id='held'").fetchone() == (run,)

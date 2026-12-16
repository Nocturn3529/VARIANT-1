"""Native direct commands and terminal events in isolated offline profiles."""

import json
import sqlite3
from contextlib import closing

import psutil
import pytest

from tests.test_rust_host import BINARY, frame, native_session, provider, running, submit
from tests.test_rust_host_reply_recovery import read_task, resume

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")
PRIVATE = "private-fixture-argument"


def utility(ws, sid, ticket, message):
    submit(ws, sid, ticket, message)
    start = frame(ws, "start", session_id=sid, ticket_id=ticket)
    owner = {key: start[key] for key in ("session_id", "ticket_id", "run_id", "admission_id")}
    assert all(owner.values())
    done = frame(ws, "done", **owner, status="ok", durable=True)
    terminal = frame(ws, "run:settled", **owner, status="ok", durable=True, settled=True)
    assert terminal["schema"] == "variant1.run-settled.v1"
    receipt = terminal["receipt"]
    assert receipt == done["receipt"]
    assert receipt["run_id"] == owner["run_id"] and receipt["settled"] is True
    assert receipt["llm_calls"] == receipt["provider_attempts"] == receipt["tool_calls"] == 0
    assert receipt["models"] == receipt["routes"] == []
    assert PRIVATE not in json.dumps([done, terminal])
    return done


def test_commands_without_an_engine_replay_only_the_committed_receipt(tmp_path):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            done = utility(ws, sid, "direct", "  /SyStEM-STaTUs\n ")
            result = done["text"]
            assert result.startswith("System status\n")
            assert all(field in result for field in ["CPU:", "RAM:", "Disk (", "Battery:", "Web search:"])
            assert "MiB" in result and "GiB" in result
            answer = utility(ws, sid, "usage", "/system-status\n" + PRIVATE)
            assert "without arguments" in answer["text"]
            retired = utility(ws, sid, "retired", "/REMEMBER " + PRIVATE)
            assert "retired" in retired["text"] and "session.context()" in retired["text"]
            assert not psutil.Process(host.proc.pid).children()
        host.shutdown()
        assert PRIVATE not in host.log.read_text()

    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            submit(ws, sid, "direct", "  /SyStEM-STaTUs\n ")
            prior = frame(ws, "chat:execution", session_id=sid, ticket_id="direct")["submission"]
            assert prior["status"] == "settled" and prior["run_id"] == done["run_id"]
            assert prior["settlement"]["final_reply"] == result
            ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
            view = frame(ws, "chat:session")
            assert PRIVATE not in json.dumps(view)
            replies = [
                row["text"] for row in view["session"]["messages"]
                if row["role"] == "assistant" and row.get("run_id") == done["run_id"]
            ]
            assert replies == [result]
        host.shutdown()


def test_local_commands_never_send_arguments_attachments_or_steering_to_a_model(tmp_path, provider):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            utility(ws, sid, "local", "/remember " + PRIVATE)
            utility(ws, sid, "invalid", "/system-status " + PRIVATE)
            ws.send(json.dumps({"type": "chat", "session_id": sid, "ticket_id": "file",
                                "text": "/system-status", "client_id": "client",
                                "attachments": [{"name": PRIVATE, "kind": "text", "text": PRIVATE}]}))
            frame(ws, "chat:rejected", session_id=sid, ticket_id="file", error="command_has_attachments")
            assert not provider.calls
            submit(ws, sid, "normal", "/system-status-extra")
            run = frame(ws, "start", session_id=sid, ticket_id="normal")
            done = frame(ws, "done", run_id=run["run_id"], status="ok", durable=True)
            terminal = frame(ws, "run:settled", run_id=run["run_id"], settled=True)
            assert done["receipt"] == terminal["receipt"]
            assert len(provider.calls) == 1 and PRIVATE not in json.dumps(provider.calls)
            submit(ws, sid, "active", "hold")
            active = frame(ws, "start", session_id=sid, ticket_id="active")
            assert provider.hold.wait(4)
            try:
                submit(ws, sid, "not-steering", "/remember " + PRIVATE)
                frame(ws, "chat:queue_rejected", error="command_requires_idle_chat", accepted=False)
            finally:
                provider.release.set()
            frame(ws, "done", run_id=active["run_id"])
            frame(ws, "run:settled", run_id=active["run_id"])
            assert len(provider.calls) == 2 and PRIVATE not in json.dumps(provider.calls)
        host.shutdown()


def unconfirmed(ws, sid, run):
    ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
    session = frame(ws, "chat:session")["session"]
    assert session["messages"][-1]["run_id"] == run
    saved = session["last_run_receipt"]
    assert saved["run_id"] == run
    assert saved["status"] == "unknown" and saved["settled"] is False and saved["settled_at"] == 0


@pytest.mark.parametrize("failure", ["ABORT,'fixture'", "IGNORE"])
def test_settlement_failure_is_unknown_without_retry(tmp_path, provider, failure):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, closing(sqlite3.connect(tmp_path / "data/astb/astb.sqlite3")) as db:
            sid = native_session(ws)
            db.execute(f"""CREATE TRIGGER fail_receipt BEFORE INSERT ON astb_run_settlement
                         BEGIN SELECT RAISE({failure}); END""")
            submit(ws, sid, "lost", "one model call")
            start = frame(ws, "start", session_id=sid, ticket_id="lost")
            owner = {key: start[key] for key in ("session_id", "ticket_id", "run_id", "admission_id")}
            done = frame(ws, "done", **owner, durable=False)
            assert done["receipt"]["settled"] is False
            unknown = frame(ws, "activity", **owner, event="run:settlement_unknown", status="unknown")
            assert "receipt" not in unknown
            assert done["receipt"]["status"] == "unknown" and done["receipt"]["settled_at"] == 0
            unconfirmed(ws, sid, owner["run_id"])
            db.execute("DROP TRIGGER fail_receipt")
            submit(ws, sid, "lost", "one model call")
            assert frame(ws, "chat:execution", ticket_id="lost")["submission"]["status"] == "unknown"
            assert len(provider.calls) == 1
        host.shutdown()
        assert "event=run:settlement_unknown" in host.log.read_text()

    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            unconfirmed(ws, sid, owner["run_id"])
            task = read_task(ws, sid)
            assert task["status"] == "awaiting_settlement" and task["ticket_id"] == "lost"
            submit(ws, sid, "direct", "/system-status invalid")
            while True:
                event = json.loads(ws.recv(timeout=5))
                if event.get("ticket_id") == "direct" and event["type"] in ("chat:rejected", "run:settled"):
                    break
            current = read_task(ws, sid, "verify")
            assert current and current["task_id"] == task["task_id"]
            assert event["type"] == "chat:rejected" and event["error"] == "transcript_commit_required"
            submit(ws, sid, "lost", "one model call")
            assert frame(ws, "chat:execution", ticket_id="lost")["submission"]["status"] == "unknown"
            assert resume(ws, current, "approved", "chat:recovered")["settled"]
            submit(ws, sid, "lost", "one model call")
            assert frame(ws, "chat:execution", ticket_id="lost")["submission"]["status"] == "settled"
            utility(ws, sid, "after", "/system-status invalid")
            assert len(provider.calls) == 1
        host.shutdown()


def observed_before_snapshot(ws, sid, *, collect=None):
    ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
    changes = []
    for _ in range(50):
        event = json.loads(ws.recv(timeout=4))
        if event["type"] == "chat:session":
            assert event["session"]["id"] == sid
            return changes, event["session"]
        if collect is not None:
            collect.append(event)
        if event["type"] == "chat:appended":
            changes.append(event)
    pytest.fail("no snapshot after the turn")


def test_append_is_one_committed_turn_scoped_to_the_current_view(tmp_path, provider):
    with running(tmp_path, mode="native") as host:
        with host.ws() as owner, host.ws() as watching, host.ws() as switching, host.ws() as passive:
            sid = native_session(owner)
            frame(passive, "hello", service_runtime="native")
            assert native_session(watching) == native_session(switching) == sid
            utility(owner, sid, "earlier", "/remember old")
            assert not observed_before_snapshot(passive, sid)[0]
            assert len(observed_before_snapshot(watching, sid)[0]) == 1
            assert len(observed_before_snapshot(switching, sid)[0]) == 1
            switching.send('{"type":"chat:session:new","request_id":"second"}')
            other = frame(switching, "chat:session")["session"]["id"]
            assert other != sid
            with (host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached,
                  host.ws(f"&view_role=detached_chat&view_chat_id={other}") as elsewhere):
                assert native_session(detached) == sid
                assert native_session(elsewhere) == other
                submit(owner, sid, "second-turn", "one model call")
                start = frame(owner, "start", ticket_id="second-turn", client_id="client", source="chat")
                binding = {k: start[k] for k in ("session_id", "ticket_id", "run_id", "admission_id")}
                done = frame(owner, "done", **binding, status="ok", durable=True)
                append = frame(owner, "chat:appended", **binding, client_id="client", source="chat")
                frame(owner, "run:settled", **binding)
                assert append["meta"]["id"] == sid
                assert append["messages"] == [append["user"], append["assistant"]]
                assert append["user"]["ticket_id"] == "second-turn"
                assert append["user"]["text"] == "one model call"
                assert append["assistant"]["text"] == done["text"]
                assert append["assistant"]["run_id"] == done["run_id"]
                assert len({row["node_id"] for row in append["messages"]}) == 2
                for peer in (watching, detached, passive):
                    events, view = observed_before_snapshot(peer, sid)
                    assert events == [append]
                    assert view["messages"][-2:] == append["messages"]
                    assert view["last_run_receipt"]["settled"] is True
                for peer in (switching, elsewhere):
                    assert not observed_before_snapshot(peer, other)[0]
                submit(owner, sid, "second-turn", "one model call")
                prior = frame(owner, "chat:execution", ticket_id="second-turn")["submission"]
                assert prior["status"] == "settled" and prior["run_id"] == start["run_id"]
                assert not observed_before_snapshot(watching, sid)[0]
                assert len(provider.calls) == 1
        host.shutdown()



def test_committed_turn_includes_delivered_inputs_and_excludes_navigated_owner(tmp_path, provider):
    from tests.test_rust_host_input import queue

    with running(tmp_path, mode="native") as host:
        with host.ws() as owner, host.ws() as other:
            sid = native_session(owner)
            assert native_session(other) == sid
            utility(owner, sid, "before", "/remember")
            assert len(observed_before_snapshot(other, sid)[0]) == 1
            submit(owner, sid, "root", "hold")
            start = frame(owner, "start", ticket_id="root")
            assert provider.hold.wait(3)
            try:
                queue(owner, sid, start, "then", "follow_up")
                queue(owner, sid, start, "now", "steer")
                owner.send('{"type":"chat:session:new","request_id":"elsewhere"}')
                moved = frame(owner, "chat:session")["session"]["id"]
                assert moved != sid
            finally:
                provider.release.set()
            frame(owner, "run:settled", run_id=start["run_id"], durable=True)
            observed = []
            events, view = observed_before_snapshot(other, sid, collect=observed)
            assert [e["id"] for e in observed if e["type"] == "chat:queue_progress"] == ["now", "then"]
            assert len(events) == 1
            items = events[0]["messages"]
            assert len(items) == 6
            assert [item["ticket_id"] for item in items if item["role"] == "user"] == ["root", "now", "then"]
            assert items == view["messages"][-6:]
            assert events[0]["user"] == items[0] and events[0]["assistant"] == items[-1]
            assert not observed_before_snapshot(owner, moved)[0]
        host.shutdown()



def test_navigation_stops_goal_and_queue_observation_on_other_main_windows(tmp_path, provider):
    from tests.test_rust_host_input import queue, send

    with running(tmp_path, mode="native") as host:
        with host.ws() as owner, host.ws() as moved, host.ws() as passive:
            sid = native_session(owner)
            assert native_session(moved) == sid
            frame(passive, "hello")
            moved.send('{"type":"chat:session:new","request_id":"move"}')
            other = frame(moved, "chat:session")["session"]["id"]
            assert other != sid
            submit(owner, sid, "initial", "hold")
            start = frame(owner, "start", ticket_id="initial")
            assert provider.hold.wait(3)
            try:
                queue(owner, sid, start, "private-follow-up", "follow_up")
            finally:
                provider.release.set()
            frame(owner, "chat:queue_progress", id="private-follow-up", session_id=sid)
            frame(owner, "run:settled", run_id=start["run_id"], durable=True)
            send(owner, sid, "goal:submit", "launch", objective="private-objective", token_budget=200)
            frame(owner, "goal:accepted", request_id="launch")
            frame(owner, "goal:updated", session_id=sid)
            frame(owner, "run:settled", session_id=sid, durable=True)
            for ws in (moved, passive):
                seen = []
                changes, _ = observed_before_snapshot(ws, other, collect=seen)
                assert not changes
                assert not any(event["type"] in {"chat:queue_progress", "goal:updated"} for event in seen)
                assert "private-follow-up" not in json.dumps(seen)
                assert "private-objective" not in json.dumps(seen)
        host.shutdown()

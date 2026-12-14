"""The native host with temporary storage, a loopback provider and real CPython."""

import hashlib
import json
import sqlite3
from contextlib import closing

import pytest

from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit, worker_reply
from tests.test_rust_host_input import send

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def current(ws, sid):
    send(ws, sid, "goal:current:get", "get")
    return frame(ws, "goal:current", request_id="get", session_id=sid)["result"]["goal"]


def test_cell_execution_is_attributed_to_each_admitted_goal(tmp_path, provider):
    command = (
        "import sys\n"
        "result = tools.run_command(argv=[sys.executable, '-c', 'print(17)'], "
        "idempotency_key='same-key', timeout=10)\n"
        "print('command complete')\n"
    )
    provider.tool = {"category": "build", "code": command + "session.update_goal(status='complete')"}
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        owners = []
        for request in ("first", "second"):
            send(ws, sid, "goal:submit", request, objective=request)
            goal = frame(ws, "goal:accepted", request_id=request)["result"]["goal"]
            owners.append(("goal", goal["goal_id"]))
            turn = frame(ws, "start", session_id=sid)
            frame(ws, "run:settled", run_id=turn["run_id"], durable=True)
            assert "command complete" in worker_reply(provider)["text"]
            stored = current(ws, sid)
            assert stored["status"] == "complete"
            send(ws, sid, "goal:control", "clear-" + request, action="clear",
                 goal_id=goal["goal_id"], expected_version=stored["version"])
            frame(ws, "goal:accepted", request_id="clear-" + request)
        assert owners[0] != owners[1]
        provider.tool = {"category": "build", "code": command}
        submit(ws, sid, "ordinary", "unattributed")
        finish(ws, sid, "ordinary")
        owners.append(("chat", sid))
        with closing(sqlite3.connect(tmp_path / "data/execution/execution.sqlite3")) as db:
            rows = db.execute("SELECT process_id,owner_kind,owner_id,scope_json FROM execution_process").fetchall()
        assert len(rows) == 3
        assert {(kind, owner) for _, kind, owner, _ in rows} == set(owners)
        for pid, kind, owner, scope_json in rows:
            scope = json.loads(scope_json)
            assert scope["chat_id"] == sid
            assert scope.get("goal_id", "") == (owner if kind == "goal" else "")
            identity = "\0".join(("process", kind, owner, "same-key")).encode()
            assert pid == "proc_" + hashlib.sha256(identity).hexdigest()


def test_goal_continuation_admits_once_after_settlement(tmp_path, provider):
    complete = {"category": "operate", "code": (
        "assert session.get_goal()['goal']['tokens_used'] == 644\n"
        "print(session.update_goal(status='complete')['goal']['status'])"
    )}
    provider.tool = lambda prompt: complete if prompt == "Continue toward the goal" else None
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        send(ws, sid, "goal:submit", "start", objective="first stage", token_budget=1024)
        goal = frame(ws, "goal:accepted")["result"]["goal"]
        first = frame(ws, "start", session_id=sid)
        frame(ws, "run:settled", run_id=first["run_id"], status="ok", durable=True)
        second = frame(ws, "start", session_id=sid)
        assert second["run_id"] != first["run_id"]
        assert second["admission_id"] != first["admission_id"]
        frame(ws, "run:settled", run_id=second["run_id"], status="ok", durable=True)
        stored = current(ws, sid)
        assert stored["goal_id"] == goal["goal_id"]
        assert stored["completed_run_id"] == second["run_id"]
        assert stored["status"] == "complete" and stored["tokens_used"] == 644
        assert len(provider.calls) == 3
        assert "complete" in worker_reply(provider)["text"]
        send(ws, sid, "chat:session:get", "messages", id=sid)
        events = [m["origin"]["event"] for m in frame(ws, "chat:session")["session"]["messages"] if m["role"] == "user"]
        assert events == ["submission", "continuation"]
        host.shutdown()


def test_goal_launch_storage_and_usage_never_repeat_on_duplicate(tmp_path, provider):
    provider.tool = {"category": "operate", "code": (
        "g = session.get_goal()['goal']\n"
        "assert g['tokens_used']==322\n"
        "print(g['objective'], session.update_goal(status='complete')['goal']['status'])\n"
    )}
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        assert current(ws, sid) is None
        send(ws, sid, "goal:submit", "request", objective="verify Ω")
        goal = frame(ws, "goal:accepted", request_id="request")["result"]["goal"]
        assert goal["session_id"] == sid and goal["status"] == "active"
        turn = frame(ws, "start", session_id=sid)
        done = frame(ws, "done", run_id=turn["run_id"], durable=True)
        assert done["status"] == "ok"
        assert "verify Ω complete" in worker_reply(provider)["text"]
        assert done["goal_event"]["goal_id"] == goal["goal_id"]
        frame(ws, "run:settled")
        stored = current(ws, sid)
        assert stored["status"] == "complete" and stored["completed_run_id"] == turn["run_id"]
        send(ws, sid, "goal:submit", "request", objective="verify Ω")
        assert frame(ws, "goal:accepted")["result"]["goal"]["status"] == "complete"
        send(ws, sid, "goal:submit", "request", objective="different")
        frame(ws, "goal:rejected", request_id="request")
        host.shutdown()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        assert current(ws, sid)["goal_id"] == goal["goal_id"]
        assert len(provider.calls) == 2
        host.shutdown()


def test_budget_stops_continuation_and_detached_window_cannot_replace(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        send(ws, sid, "goal:submit", "launch", objective="bounded", token_budget=200)
        goal = frame(ws, "goal:accepted")["result"]["goal"]
        frame(ws, "run:settled", status="ok")
        observed = current(ws, sid)
        assert observed["status"] == "budget_limited" and observed["tokens_used"] == 322
        send(ws, sid, "goal:control", "old", goal_id=goal["goal_id"], expected_version=goal["version"], action="clear")
        frame(ws, "goal:rejected", request_id="old")
        ws.send('{"type":"chat:session:new","request_id":"other"}')
        other = frame(ws, "chat:session")["session"]["id"]
        assert current(ws, other) is None
        with host.ws(f"&view_role=detached_chat&view_chat_id={other}") as detached:
            frame(detached, "hello")
            send(detached, sid, "goal:control", "foreign", goal_id=goal["goal_id"], action="clear")
            frame(detached, "error", error="detached_chat_owner_mismatch")
        assert current(ws, sid)["status"] == "budget_limited"
        send(ws, sid, "goal:control", "ok", action="clear", goal_id=goal["goal_id"], expected_version=observed["version"])
        assert frame(ws, "goal:accepted", request_id="ok")["result"]["goal"] is None
        assert len(provider.calls) == 1
        host.shutdown()


def test_operator_stop_prevents_relaunch_and_preserves_status(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        send(ws, sid, "goal:submit", "first", objective="hold")
        frame(ws, "goal:accepted")
        start = frame(ws, "start")
        assert provider.hold.wait(3)
        send(ws, sid, "cancel", "stop", run_id=start["run_id"], admission_id=start["admission_id"])
        frame(ws, "cancelling", accepted=True)
        frame(ws, "run:settled", status="cancelled")
        provider.release.set()
        assert current(ws, sid)["status"] == "paused"
        assert len(provider.calls) == 1
        host.shutdown()

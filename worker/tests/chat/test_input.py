"""Admission and safe delivery through real WebSocket connections to the native host."""

import json
import uuid

import pytest

from tests.host.test_host import BINARY, finish, frame, native_session, provider, running, submit


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def send(ws, sid, event, request, **args):
    ws.send(json.dumps({"type": event, "session_id": sid, "request_id": request, **args}))


def fence(start):
    return {name: start[name] for name in ("run_id", "admission_id")}


def queue(ws, sid, start, ticket, delivery):
    send(ws, sid, "chat", ticket, ticket_id=ticket, text=ticket, delivery=delivery, **fence(start))
    return frame(ws, "chat:queued", ticket_id=ticket, delivery=delivery, **fence(start))["queue"]


def test_pause_then_steer_and_follow_up_persist_once_in_the_same_run(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "root", "hold")
        start = frame(ws, "start", ticket_id="root")
        assert provider.hold.wait(3)
        send(ws, sid, "chat:pause", "wrong", run_id="stale")
        frame(ws, "chat:pause_state", accepted=False, error="stale_run", state="running")
        send(ws, sid, "chat:pause", "p", **fence(start))
        pausing = frame(ws, "chat:pause_state", accepted=True, state="pausing")
        queue(ws, sid, start, "later", "follow_up")
        snapshot = queue(ws, sid, start, "now", "steer")
        assert [row["text"] for row in snapshot["items"]] == ["later", "now"]
        send(ws, sid, "chat:queue:remove", "stale", ticket_id="later", expected_revision=0)
        frame(ws, "chat:queue_result", accepted=False, error="stale_queue_revision")
        provider.release.set()
        paused = frame(ws, "chat:pause_state", state="paused", **fence(start))
        assert paused["pause_revision"] > pausing["pause_revision"]
        send(ws, sid, "chat:execution:get", "lookup", ticket_id="now", **fence(start))
        observed = frame(ws, "chat:execution", request_id="lookup", busy=True)
        assert observed["submission"]["status"] == "queued"
        assert len(provider.calls) == 1
        snapshot = {k: v for k, v in paused.items() if k != "accepted"}
        assert observed["pause"] == snapshot
        send(ws, sid, "chat:runtime:get", "state")
        runtime = frame(ws, "chat:runtime", request_id="state")["runtime"]
        assert runtime["pause_state"] == "paused" and runtime["pause_revision"] == paused["pause_revision"]
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as observer:
            frame(observer, "hello")
            send(observer, sid, "chat:execution:get", "lookup", **fence(start))
            assert frame(observer, "chat:execution", request_id="lookup")["pause"] == snapshot
            send(ws, sid, "chat:resume", "r", **fence(start))
            frame(ws, "chat:pause_state", state="running", accepted=True)
            frame(observer, "chat:pause_state", state="running", accepted=True)
            frame(observer, "chat:queue_progress", id="now", state="delivered", **fence(start))
        for ticket in ("now", "later"):
            frame(ws, "chat:queue_progress", id=ticket, state="delivered", **fence(start))
        frame(ws, "done", status="ok", durable=True, **fence(start))
        frame(ws, "run:settled", **fence(start))
        assert len(provider.calls) == 3
        assert [c["messages"][-1]["content"].splitlines()[0] for c in provider.calls] == ["hold", "now", "later"]
        send(ws, sid, "chat:session:get", "current", id=sid)
        messages = frame(ws, "chat:session")["session"]["messages"]
        assert [m["text"] for m in messages] == ["hold", "Answer from test-A", "now", "Answer from test-A", "later", "Answer from test-A"]
        host.shutdown()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        for ticket in ("root", "now", "later"):
            send(ws, sid, "chat:execution:get", ticket, ticket_id=ticket, **fence(start))
            event = frame(ws, "chat:execution", request_id=ticket, busy=False)
            assert event["submission"]["status"] == "settled"
            assert event["submission"]["settlement"] == event["settlement"]
            assert not event["queue"]["items"]
        submit(ws, sid, "root", "hold")
        assert frame(ws, "chat:execution", ticket_id="root")["submission"]["status"] == "settled"
        submit(ws, sid, "root", "different")
        frame(ws, "chat:rejected", error="submission_ticket_conflict")
        assert len(provider.calls) == 3
        submit(ws, sid, "next", "new turn")
        finish(ws, sid, "next")
        assert [c["content"] for c in provider.calls[-1]["messages"] if c["role"] == "user"][:-1] == ["hold", "now", "later"]
        host.shutdown()


def test_cancel_parks_input_until_revision_checked_continue(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "root", "hold")
        start = frame(ws, "start")
        assert provider.hold.wait(3)
        queue(ws, sid, start, "next", "follow_up")
        send(ws, sid, "cancel", "stop", **fence(start))
        frame(ws, "cancelling", accepted=True)
        frame(ws, "run:settled", status="cancelled")
        provider.release.set()
        send(ws, sid, "chat:queue:get", "q")
        parked = frame(ws, "chat:queue_snapshot", request_id="q")
        assert [i["state"] for i in parked["items"]] == ["parked"]
        send(ws, sid, "chat:queue:continue", "stale", expected_revision=0, ticket_id="next")
        frame(ws, "chat:queue_result", accepted=False, error="stale_queue_revision")
        assert len(provider.calls) == 1
        send(ws, sid, "chat:queue:continue", "resume", expected_revision=parked["revision"], ticket_id="next")
        frame(ws, "chat:queue_result", accepted=True)
        finish(ws, sid, "next")
        assert len(provider.calls) == 2
        assert provider.calls[-1]["messages"][-1]["content"].startswith("next")
        host.shutdown()


def test_reconnect_observation_and_tool_proof_never_repeat_a_cell(tmp_path, provider):
    provider.tool = {"category": "build", "code": "open('tested','a').write('x')"}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            origin = frame(ws, "hello")["submission_origin"]
            ws.send('{"type":"chat:sessions"}')
            sid = frame(ws, "chat:sessions")["active_id"]
            ticket = origin + "." + str(uuid.uuid4())
            send(ws, sid, "chat:execution:get", "absent", ticket_id=ticket)
            assert frame(ws, "chat:execution")["submission"]["status"] == "absent"
            submit(ws, sid, ticket, "execute")
            start = frame(ws, "start")
            execution = frame(ws, "activity", event="tool:start", outer_tool_call_id="test-call")["call_id"]
            assert execution and execution != "test-call"
            frame(ws, "run:settled", status="ok")
        with host.ws() as ws:
            frame(ws, "hello")
            send(ws, sid, "chat:execution:get", "proof", ticket_id=ticket, call_ids=["test-call", execution], **fence(start))
            proof = frame(ws, "chat:execution", request_id="proof")
            assert proof["submission"]["status"] == "settled"
            assert {row["call_id"]: row["state"] for row in proof["calls"]} == {
                "test-call": "succeeded", execution: "succeeded",
            }
            assert "tested" not in json.dumps(proof["calls"])
            submit(ws, sid, ticket, "execute")
            assert frame(ws, "chat:execution", ticket_id=ticket)["submission"]["status"] == "settled"
            assert (tmp_path / "tested").read_text() == "x" and len(provider.calls) == 2
            host.shutdown()

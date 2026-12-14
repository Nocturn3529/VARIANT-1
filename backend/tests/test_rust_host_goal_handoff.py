"""Goal handoff runs only on temporary databases and a synthetic loopback provider."""

import psutil
import pytest

from chat_goals import ChatGoalStore
from tests.test_rust_host import BINARY, adapter_child, frame, provider, running, submit
from tests.test_rust_host_goals import current
from tests.test_rust_host_input import send
from tests.test_rust_host_profile_handoff import review

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
OBJECTIVE = "finish the offline check Ω"


def open_chat(ws):
    frame(ws, "hello")
    ws.send('{"type":"chat:sessions"}')
    sid = frame(ws, "chat:sessions")["active_id"]
    send(ws, sid, "chat:session:get", "view", id=sid)
    assert frame(ws, "chat:session")["session"]["id"] == sid
    return sid


def interrupt(profile, provider, mode):
    with running(profile, mode=mode) as host, host.ws() as ws:
        sid = open_chat(ws)
        submit(ws, sid, "held", "hold")
        frame(ws, "start", ticket_id="held")
        assert provider.hold.wait(5)
        send(ws, sid, "goal:submit", "preserved", objective=OBJECTIVE, token_budget=512)
        goal = frame(ws, "goal:accepted", session_id=sid, request_id="preserved")["result"]["goal"]
        assert goal["status"] == "active" and goal["submission_pending"]
        if mode == "adapter":
            adapter, = [p for p in psutil.Process(host.proc.pid).children() if adapter_child(p)]
            adapter.kill()
        else:
            host.proc.kill()
        assert host.proc.wait(timeout=12) != 0
        provider.release.set()
    store = ChatGoalStore(str(profile / "data/work/work.sqlite3"))
    charged, _ = store.apply_token_delta(goal["goal_id"], 11)
    return sid, charged


@pytest.mark.parametrize("source,target", [
    ("adapter", "native"),
    ("native", "native"),
    ("native", "adapter"),
    ("adapter", "native-trial"),
    ("native", "native-trial"),
])
def test_an_active_goal_needs_an_explicit_decision_after_handoff(tmp_path, provider, source, target):
    chat, prior = interrupt(tmp_path, provider, source)
    provider.tool = {"category": "operate", "code": "session.update_goal(status='complete')"}
    with running(tmp_path, mode=target) as host, host.ws() as ws:
        assert open_chat(ws) == chat
        held = current(ws, chat)
        assert held["status"] == "paused" and not held["continuing"], held
        assert held["version"] == prior.version + 1 and held["status_reason"]
        assert held["goal_id"] == prior.goal_id and held["tokens_used"] == 11
        assert held["objective"] == OBJECTIVE and held["request_id"] == "preserved"
        assert held["submission_pending"] and len(provider.calls) == 1
        host.shutdown()
    with running(tmp_path, mode=target) as host, host.ws() as ws:
        assert open_chat(ws) == chat
        assert current(ws, chat) == held
        if target != "adapter" and source == "adapter":
            review(ws, chat, 1)
        assert current(ws, chat) == held
        send(ws, chat, "goal:control", "old", action="resume", goal_id=prior.goal_id,
             expected_version=prior.version)
        frame(ws, "goal:rejected", request_id="old")
        assert current(ws, chat) == held and len(provider.calls) == 1
        if target != "adapter":
            send(ws, chat, "goal:control", "resume", action="resume", goal_id=prior.goal_id,
                 expected_version=held["version"])
            frame(ws, "goal:accepted", request_id="resume")
            event = frame(ws, "start", session_id=chat)
            frame(ws, "run:settled", run_id=event["run_id"], status="ok")
            final = current(ws, chat)
            assert final["status"] == "complete" and final["goal_id"] == prior.goal_id, final
            assert final["tokens_used"] == 333
            assert len(provider.calls) == 3
        host.shutdown()

"""Only the current owner can start work from an observed goal."""

import json

import pytest

from tests.test_rust_host import BINARY, frame, native_session, provider, running
from tests.test_rust_host_goal_handoff import interrupt, open_chat
from tests.test_rust_host_goals import current
from tests.test_rust_host_input import send
from tests.test_rust_host_windows import moved, open_window, pinned

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def rejection(socket, chat, request, reason):
    for _ in range(100):
        event = json.loads(socket.recv(timeout=12))
        if event.get("request_id") == request:
            assert event["type"] == "goal:rejected", event["type"]
            assert event["session_id"] == chat and event["reason_code"] == reason, event.get("reason_code")
            return
    pytest.fail("Missing goal rejection")


def denied(socket, chat, req):
    send(socket, chat, "goal:submit", req, objective="no active permission")
    rejection(socket, chat, req, "window_not_owner")


def test_goal_mutations_stay_with_the_confirmed_chat_window(tmp_path, provider):
    provider.tool = {"category": "operate", "code": "session.update_goal(status='complete')"}
    with running(tmp_path, mode="native") as host, host.ws() as main:
        sid = native_session(main)
        with host.ws(pinned(sid, view_handoff=1)) as child:
            key = open_window(child, sid)
            send(child, sid, "goal:submit", "pending", objective="unconfirmed")
            frame(child, "error", request_id="pending", session_id=sid, error="window_not_owner")
            assert current(main, sid) is None
            moved(main, child, sid, key)
            denied(main, sid, "former")
            assert current(child, sid) is None and not provider.calls
            send(child, sid, "goal:submit", "attached", objective="confirmed")
            frame(child, "goal:accepted", request_id="attached")
            frame(child, "run:settled", session_id=sid, status="ok")
            complete = current(child, sid)
            assert complete["status"] == "complete"
            moved(child, main, sid, key, "return", "back")
            send(child, sid, "goal:control", "retired", goal_id=complete["goal_id"],
                 action="clear", expected_version=complete["version"])
            frame(child, "error", request_id="retired", session_id=sid, error="window_not_owner")
            assert current(main, sid) == complete
        main.send('{"type":"chat:session:new","request_id":"other"}')
        assert frame(main, "chat:session")["session"]["id"] != sid
        denied(main, sid, "wrong-chat")
        assert current(main, sid) == complete and len(provider.calls) == 2
        host.shutdown()


@pytest.mark.parametrize("mode", ["adapter", "native"])
def test_resume_requires_observed_integer_version(tmp_path, provider, mode):
    sid, prior = interrupt(tmp_path, provider, mode)
    if mode == "adapter":
        from chat_goals import ChatGoalStore

        db = ChatGoalStore(str(tmp_path / "data/work/work.sqlite3"))
        db.transition(prior.goal_id, "paused", expected_version=prior.version)
    with running(tmp_path, mode=mode) as host, host.ws() as ws:
        assert open_chat(ws) == sid
        held = current(ws, sid)
        assert held["status"] == "paused"
        for idx, value in enumerate((None, "", True, str(held["version"]), float(held["version"]))):
            request = str(idx)
            send(ws, sid, "goal:control", request, action=" ReSuMe ", goal_id=prior.goal_id,
                 **({} if value is None else {"expected_version": value}))
            rejection(ws, sid, request, "GoalValidationError")
        assert current(ws, sid) == held and len(provider.calls) == 1
        host.shutdown()


def test_returning_to_python_requires_catalog_approval_before_goal_resume(tmp_path, provider):
    from tests.test_rust_host_catalog_first_use import approve, setup

    sid, prior = interrupt(tmp_path, provider, "native")
    provider.tool = {"category": "operate", "code": "session.update_goal(status='complete')"}
    with running(tmp_path, mode="adapter") as host, host.ws() as ws:
        assert open_chat(ws) == sid
        held = current(ws, sid)
        review = setup(ws, sid)
        assert held["status"] == "paused"
        fields = {"action": "resume", "goal_id": prior.goal_id, "expected_version": held["version"]}
        send(ws, sid, "goal:control", "unreviewed", **fields)
        rejection(ws, sid, "unreviewed", "GoalValidationError")
        assert current(ws, sid) == held and len(provider.calls) == 1
        approve(ws, review)
        assert current(ws, sid) == held and len(provider.calls) == 1
        send(ws, sid, "goal:control", "reviewed", **fields)
        frame(ws, "goal:accepted", request_id="reviewed")
        frame(ws, "run:settled", session_id=sid, status="ok")
        result = current(ws, sid)
        assert result["goal_id"] == prior.goal_id and result["status"] == "complete"
        assert len(provider.calls) == 3
        host.shutdown()

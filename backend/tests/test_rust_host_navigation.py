"""Navigation receipts used by the main deck and pinned chat windows."""

import json

import pytest

from tests.test_rust_host import BINARY, frame, native_session, running


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def current(ws):
    ws.send('{"type":"chat:session:get"}')
    reply = frame(ws, "chat:session")
    assert "navigation" not in reply
    return reply["session"]["id"]


def navigate(ws, key, target=None, *, rejected=None):
    request = {"request_id": key}
    if target is None:
        request["type"] = "chat:session:new"
    else:
        request.update(type="chat:session:switch", id=target)
    ws.send(json.dumps(request))
    expected = {"request_id": key, "requested_id": target or ""}
    if rejected:
        reply = frame(ws, "chat:switch:result", **expected)
        assert reply["status"] == "rejected" and reply["error"] == rejected
        return reply["effective_id"]
    reply = frame(ws, "chat:session")
    sid = reply["session"]["id"]
    assert reply["navigation"] == {
        **expected, "status": "created" if target is None else "switched", "effective_id": sid,
    }
    if target is not None:
        assert sid == target
    return sid


def test_navigation_preserves_current_view_and_correlates_rejections(tmp_path):
    with running(tmp_path, mode="native") as host:
        with host.ws() as a, host.ws() as b:
            first = native_session(a)
            assert native_session(b) == first
            second = navigate(a, "create")
            assert second != first
            assert navigate(a, "create") == second
            assert current(b) == first and current(a) == second
            assert navigate(b, "missing", "deleted", rejected="session_unavailable") == first
            assert navigate(a, "empty", "", rejected="session_unavailable") == second
            assert current(b) == first and current(a) == second
            assert navigate(a, "one", first) == first
            assert navigate(b, "two", second) == second
            assert current(a) == first and current(b) == second
        host.shutdown()


def test_pinned_navigation_denies_other_chat_without_changing_main(tmp_path):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            first = native_session(ws)
            second = navigate(ws, "second")
            with host.ws(f"&view_role=detached_chat&view_chat_id={first}") as pinned:
                assert native_session(pinned) == first
                assert navigate(pinned, "get", first) == first
                assert navigate(pinned, "blocked", second, rejected="detached_chat_owner_mismatch") == first
                assert current(pinned) == first and current(ws) == second
        host.shutdown()

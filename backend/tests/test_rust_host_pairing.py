"""Local operator approvals use synthetic rows without starting an adapter."""

import json
import uuid

import pytest

from tests.test_rust_host import BINARY, frame, native_session, running


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")


def _quiet_until_list(ws):
    ws.send('{"type":"chat:sessions"}')
    for _ in range(32):
        event = json.loads(ws.recv(timeout=5))
        assert not event["type"].startswith("messaging:"), event
        if event["type"] == "chat:sessions":
            return
    raise AssertionError("missing chat list")


def _state(ws):
    ws.send('{"type":"messaging:get"}')
    event = frame(ws, "messaging:gateway")
    assert event["pairing_deny_supported"] is True and event["config_error"] == ""
    return event["pairing"]


def _review(ws, decision):
    ws.send('{"type":"messaging:get"}')
    guard = frame(ws, "messaging:gateway")["pairing_guard"]
    ws.send(json.dumps({**decision, "expected_pairing_guard": guard,
                        "client_request_id": str(uuid.uuid4()), "confirmed": True}))


def test_approval_updates_are_live_only_for_subscribed_main_views(tmp_path):
    config = tmp_path / "config"
    config.mkdir()
    requests = [{"platform": "telegram", "request_id": f"pending-{user}", "user_id": user,
                 "conversation_id": "room", "user_name": "Fixture"} for user in ("7", "8")]
    path = config / "messaging.json"
    path.write_text(json.dumps({"pairing": {"pending": requests, "approved": []}}))
    with running(tmp_path, mode="native") as host, host.ws() as owner:
        sid = native_session(owner)
        assert _state(owner)["pending"] == requests
        with host.ws() as other, host.ws() as passive, \
                host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
            for ws in (other, passive, detached):
                frame(ws, "hello", service_runtime="native")
            assert _state(other)["pending"] == requests
            detached.send('{"type":"messaging:get"}')
            frame(detached, "messaging:error")
            decision = {"type": "messaging:pairing:deny", "platform": "telegram",
                        "request_id": requests[0]["request_id"], "user_id": "7"}
            detached.send(json.dumps(decision))
            frame(detached, "messaging:error")
            for user in (None, "8", [], True):
                _review(owner, {**decision, "user_id": user})
                frame(owner, "messaging:error")
            _quiet_until_list(other)
            assert _state(owner)["pending"] == requests
            _review(owner, decision)
            denied = frame(owner, "messaging:gateway")["pairing"]
            assert denied == {"approved": [], "pending": requests[1:]}
            assert frame(other, "messaging:gateway")["pairing"] == denied
            assert json.loads(path.read_text())["pairing"] == denied
            decision["type"] = "messaging:pairing:approve"
            _review(other, decision)
            frame(other, "messaging:error")
            _quiet_until_list(owner)
            _review(other, {**decision, "request_id": "pending-8", "user_id": "8"})
            approved = frame(other, "messaging:gateway")["pairing"]
            assert not approved["pending"] and len(approved["approved"]) == 1
            assert approved["approved"][0]["user_id"] == "8"
            assert frame(owner, "messaging:gateway")["pairing"] == approved
            with host.ws() as late:
                frame(late, "hello", service_runtime="native")
                _quiet_until_list(late)
                assert _state(late) == approved
                _review(owner, {"type": "messaging:pairing:revoke",
                                "platform": "telegram", "user_id": "8"})
                for ws in (late, owner, other):
                    assert frame(ws, "messaging:gateway")["pairing"] == {"pending": [], "approved": []}
                    _quiet_until_list(ws)
            for ws in (passive, detached):
                _quiet_until_list(ws)
    assert json.loads(path.read_text())["pairing"] == {"approved": [], "pending": []}
    assert not (config / "messaging.sqlite3").exists()

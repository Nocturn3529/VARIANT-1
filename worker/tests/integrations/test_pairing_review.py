"""Operator decisions are bound to the main socket and its last explicit read."""

import json
import re
import uuid

import pytest

from tests.host.test_host import BINARY, frame, native_session, running
from tests.integrations.test_pairing import _quiet_until_list


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")
ROW = {"platform": "telegram", "user_id": "7", "user_name": "First",
       "conversation_id": "room", "request_id": "pending-7"}


def _read(ws):
    client = str(uuid.uuid4())
    ws.send(json.dumps({"type": "messaging:get", "client_request_id": client}))
    reply = frame(ws, "messaging:gateway")
    assert reply["client_request_id"] == client
    assert reply["pairing_guard_required"] is True
    assert re.fullmatch("[a-f0-9]{64}", reply["pairing_guard"])
    return reply["pairing_guard"]


def _decide(ws, proof, action="approve", *, refused=True, **changes):
    client = str(uuid.uuid4())
    decision = {"type": f"messaging:pairing:{action}", "platform": "telegram", "user_id": "7",
                "expected_pairing_guard": proof, "confirmed": True, "client_request_id": client}
    if action != "revoke":
        decision["request_id"] = "pending-7"
    ws.send(json.dumps({**decision, **changes}))
    reply = frame(ws, "messaging:error" if refused else "messaging:gateway")
    assert reply["client_request_id"] == client
    assert "pairing_guard" not in reply and proof not in json.dumps(reply)
    return reply


def _seed(root, pending=None, approved=None):
    path = root / "config/messaging.json"
    path.parent.mkdir(exist_ok=True)
    path.write_text(json.dumps({"pairing": {"pending": [ROW] if pending is None else pending,
                                             "approved": approved or []}}))
    return path


def test_unguarded_approval_cannot_commit_a_changed_request(tmp_path):
    path = _seed(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        ws.send('{"type":"messaging:get"}')
        frame(ws, "messaging:gateway")
        _seed(tmp_path, [{**ROW, "conversation_id": "changed"}])
        before = path.read_bytes()
        ws.send(json.dumps({"type": "messaging:pairing:approve", "platform": "telegram",
                            "user_id": "7", "request_id": "pending-7"}))
        reply = json.loads(ws.recv(timeout=5))
        assert path.read_bytes() == before
        assert reply["type"] == "messaging:error"


def test_review_is_one_use_private_and_only_for_main(tmp_path):
    path = _seed(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as owner:
        chat = native_session(owner)
        with host.ws() as other, host.ws() as passive, \
                host.ws(f"&view_role=detached_chat&view_chat_id={chat}") as pinned:
            for ws in (other, passive, pinned):
                frame(ws, "hello")
            old, proof = _read(owner), _read(owner)
            denied = _read(other)
            assert len({old, proof, denied}) == 3
            before = path.read_bytes()
            _decide(other, proof)
            _decide(pinned, proof)
            _decide(owner, old)
            _decide(owner, proof)
            _decide(other, denied)
            for changes in ({"confirmed": False}, {"confirmed": 1}, {"user_id": 7},
                            {"unexpected": True}, {"request_id": "other"}, {"user_id": "other"}):
                _decide(owner, _read(owner), **changes)
            assert path.read_bytes() == before
            _quiet_until_list(other)
            approved = _decide(owner, _read(owner), refused=False)
            change = frame(other, "messaging:gateway")
            assert "client_request_id" not in change and "pairing_guard" not in change
            assert change["pairing"] == approved["pairing"]
            assert change["pairing"]["approved"][0]["user_id"] == "7"
            _decide(other, _read(other), "revoke", refused=False)
            assert frame(owner, "messaging:gateway")["pairing"]["approved"] == []
            _quiet_until_list(passive)
            _quiet_until_list(pinned)
    assert not path.with_suffix(".sqlite3").exists()


@pytest.mark.parametrize("change", ["room", "policy", "identity", "duplicate", "global", "adapter"])
def test_changed_pairing_and_policy_require_a_new_review(tmp_path, change):
    path = _seed(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        proof = _read(ws)
        cfg = json.loads(path.read_text())
        pending = cfg["pairing"]["pending"]
        if change == "room":
            pending[0]["conversation_id"] = "elsewhere"
        elif change == "policy":
            cfg["adapters"] = {"telegram": {"allowed_users": ["99"], "allowed_conversations": ["new"]}}
        elif change == "identity":
            pending[0]["user_name"] = "Replaced"
        elif change == "duplicate":
            pending.append({**ROW, "user_id": "8"})
        elif change == "global":
            cfg["enabled"] = True
        else:
            cfg["adapters"] = {"telegram": {"allow_all": True}}
        path.write_text(json.dumps(cfg))
        before = path.read_bytes()
        _decide(ws, proof)
        assert path.read_bytes() == before
        if change != "duplicate":
            assert _decide(ws, _read(ws), "deny", refused=False)["pairing"]["pending"] == []


@pytest.mark.parametrize("action,duplicate", [
    ("approve", "request"), ("deny", "user"), ("revoke", "approved"),
    ("revoke", "request"), ("revoke", "user"),
])
def test_fresh_review_cannot_authorize_ambiguous_pairing(tmp_path, action, duplicate):
    grant = {k: v for k, v in ROW.items() if k != "request_id"}
    approved = [grant] if action == "revoke" else []
    pending = [ROW]
    if duplicate == "approved":
        approved.append({**grant, "conversation_id": "second-room"})
    elif duplicate == "request":
        pending.append({**ROW, "user_id": "8"})
    else:
        pending.append({**ROW, "request_id": "other-request"})
    path = _seed(tmp_path, pending, approved)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        before = path.read_bytes()
        _decide(ws, _read(ws), action)
        assert path.read_bytes() == before

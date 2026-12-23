"""Review messaging policy with synthetic profiles and no activated transports."""

import json
import re
import uuid

import pytest

from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_credentials import FIRST, SECOND, safe, selected


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")


def inventory(ws):
    client = str(uuid.uuid4())
    ws.send(json.dumps({"type": "messaging:get", "client_request_id": client}))
    result = safe(frame(ws, "messaging:gateway", client_request_id=client))
    review = result["policy_review"]
    assert review["schema"] == "variant1.messaging-policy.v1" and review["activation"] == "separate"
    assert 1 <= review["remaining_ms"] <= 120_000
    guards = {result["pairing_guard"]}
    for change in review["changes"]:
        assert set(change) == {"adapter", "field", "previous", "value", "guard"}
        assert change["guard"] not in guards and re.fullmatch("[a-f0-9]{64}", change["guard"])
        guards.add(change["guard"])
        assert change["value"] is (not change["previous"])
    return result


def decision(snapshot, adapter="", field="enabled"):
    choices = [c for c in snapshot["policy_review"]["changes"] if c["adapter"] == adapter and c["field"] == field]
    if not choices:
        return None
    [item] = choices
    return {"type": "messaging:policy:set", "confirmed": True, "client_request_id": str(uuid.uuid4()),
            "adapter": adapter, "field": field, "value": item["value"], "previous": item["previous"],
            "expected_policy_guard": item["guard"]}


def apply(ws, msg, *, rejected=False):
    ws.send(json.dumps(msg))
    reply = safe(frame(ws, "messaging:error" if rejected else "messaging:gateway",
                       client_request_id=msg["client_request_id"]))
    assert "policy_review" not in reply and "pairing_guard" not in reply
    assert msg["expected_policy_guard"] not in json.dumps(reply)
    if rejected:
        assert reply["error"] and "policy_saved" not in reply
    else:
        assert reply["policy_saved"] == {k: msg[k] for k in ("adapter", "field", "value", "previous")}
    return reply


def save_token(ws, token):
    request = str(uuid.uuid4())
    ws.send(json.dumps({"type": "messaging:credential:set", "adapter": "telegram",
                        "request_id": request, "value": token}))
    assert safe(frame(ws, "messaging:write_result", request_id=request))["accepted"] is True


def seed(root):
    path = root / "config/messaging.json"
    path.parent.mkdir(exist_ok=True)
    path.write_text(json.dumps({"enabled": False, "adapters": {"telegram": {
        "allowed_users": ["42"], "allowed_conversations": ["chat"], "prefix": "test "}},
        "pairing": {"approved": [{"platform": "telegram", "user_id": "7"}], "pending": []},
        "sessions": {"unrelated": "kept"}}))
    return path


def test_gateway_access_and_enable_are_independent_no_launch_on_save_or_restart(tmp_path, selected):
    path = seed(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        initial = inventory(ws)
        assert decision(initial, "telegram") is None
        assert decision(initial, "telegram", "allow_all") is None
        save_token(ws, FIRST)
        protected = (path.parent / "messaging_credentials.json").read_bytes()
        proposal = decision(inventory(ws), "telegram", "allow_all")
        assert proposal["value"] is True
        reply = apply(ws, proposal)
        assert not reply["enabled"] and not json.loads(path.read_bytes())["adapters"]["telegram"].get("enabled")
        apply(ws, proposal, rejected=True)
        reply = apply(ws, decision(inventory(ws), "telegram"))
        assert not reply["enabled"]
        reply = apply(ws, decision(inventory(ws)))
        assert reply["enabled"]
        toggle = decision(inventory(ws), "telegram", "allow_all")
        assert not toggle["value"]
        apply(ws, toggle)
        assert decision(inventory(ws), "telegram", "allow_all") is None
        assert all(not item["running"] and not item["connected"] for item in reply["adapters"])
        assert (path.parent / "messaging_credentials.json").read_bytes() == protected
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        state = inventory(ws)
        assert state["enabled"] and all(not row["running"] and not row["connected"] for row in state["adapters"])
        apply(ws, decision(state, "telegram"))
        apply(ws, decision(inventory(ws)))
    saved = json.loads(path.read_bytes())
    assert saved == {"enabled": False, "adapters": {"telegram": {
        "enabled": False, "allow_all": False, "allowed_users": ["42"], "allowed_conversations": ["chat"],
        "prefix": "test "}}, "pairing": {"approved": [{"platform": "telegram", "user_id": "7"}], "pending": []},
        "sessions": {"unrelated": "kept"}}


def test_messaging_policy_fanout_has_no_proof_or_receipt_and_never_crosses_owners(tmp_path):
    path = seed(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as owner, host.ws() as other:
        sid = native_session(owner)
        native_session(other)
        owner.send('{"type":"messaging:get"}')
        assert "policy_review" not in frame(owner, "messaging:gateway")
        proposal = decision(inventory(owner))
        other_proof = decision(inventory(other))
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as pinned:
            frame(pinned, "hello")
            apply(pinned, proposal, rejected=True)
        apply(other, proposal, rejected=True)
        apply(other, other_proof, rejected=True)
        stale = decision(inventory(other))
        apply(owner, proposal)
        public = frame(other, "messaging:gateway")
        assert public["enabled"] and all(k not in public for k in
                                         ["client_request_id", "policy_review", "policy_saved", "pairing_guard"])
        apply(other, stale, rejected=True)
        assert json.loads(path.read_bytes())["enabled"] is True


def test_policy_mutations_are_exact_and_each_guard_is_for_one_change(tmp_path, selected):
    path = seed(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        save_token(ws, FIRST)
        before = path.read_bytes()
        for edit in ({"confirmed": False}, {"extra": 1}, {"previous": True}, {"value": 1},
                     {"adapter": "discord"}, {"adapter": ""}, {"field": "allow_all"}):
            proposal = decision(inventory(ws), "telegram")
            apply(ws, {**proposal, **edit}, rejected=True)
            apply(ws, proposal, rejected=True)
        state = inventory(ws)
        request = decision(state)
        apply(ws, {**request, "expected_policy_guard": state["pairing_guard"]}, rejected=True)
        state = inventory(ws)
        apply(ws, {**decision(state), "client_request_id": state["client_request_id"]}, rejected=True)
        superseded = decision(inventory(ws))
        inventory(ws)
        apply(ws, superseded, rejected=True)
        assert path.read_bytes() == before


@pytest.mark.parametrize("change", ["secret", "policy", "approved", "sessions", "unknown-adapter"])
def test_pending_policy_is_revoked_when_credentials_or_destinations_change(tmp_path, selected, change):
    path = seed(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        save_token(ws, FIRST)
        secrets = path.parent / "messaging_credentials.json"
        first = secrets.read_bytes()
        save_token(ws, SECOND)
        proposal = decision(inventory(ws), "telegram")
        assert proposal
        cfg = json.loads(path.read_bytes())
        if change == "secret":
            secrets.write_bytes(first)
        elif change == "policy":
            cfg["adapters"]["telegram"]["prefix"] = "other"
        elif change == "approved":
            cfg["pairing"]["approved"][0]["user_id"] = "different"
        elif change == "sessions":
            cfg["sessions"]["unrelated"] = "different"
        else:
            cfg["adapters"]["missing"] = {"enabled": True}
        path.write_text(json.dumps(cfg))
        before = path.read_bytes()
        apply(ws, proposal, rejected=True)
        assert path.read_bytes() == before
        if change == "unknown-adapter":
            assert decision(inventory(ws)) is None


def test_old_policy_cannot_be_used_after_another_window_switches_back(tmp_path):
    path = seed(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as editor, host.ws() as owner:
        native_session(editor)
        native_session(owner)
        proposal = decision(inventory(owner))
        for _ in range(2):
            apply(editor, decision(inventory(editor)))
            frame(owner, "messaging:gateway")
        assert json.loads(path.read_bytes())["enabled"] is False
        owner.send(json.dumps(proposal))
        result = frame(owner, "messaging:error", client_request_id=proposal["client_request_id"])
        assert result["error"] and "policy_saved" not in result
        assert json.loads(path.read_bytes())["enabled"] is False

"""Direct peer handlers only. No installed integration, account or service."""

import sys
from types import ModuleType, SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest

import ws_peers


@pytest.fixture
def peers(monkeypatch):
    handlers = {}

    def on(*names):
        def put(handler):
            for name in names:
                handlers[name] = handler
            return handler
        return put

    ws_peers.register(on)
    runtime = SimpleNamespace(peers=Mock(), sessions=SimpleNamespace(has_session=lambda chat: chat == "chat"))
    host = SimpleNamespace(require_runtime=lambda: runtime)
    adapter = Mock()
    for method in ("setup", "sessions", "launch", "connect", "answer_permission", "set_delivery_mode", "status"):
        getattr(adapter, method).return_value = {"mock": method}
    module = ModuleType("peers.grok")
    module.get_grok_integration = Mock(return_value=adapter)
    monkeypatch.setitem(sys.modules, "peers.grok", module)

    async def call(op, **fields):
        kind = f"peers:grok:{op}"
        sock = SimpleNamespace(send_json=AsyncMock())
        await handlers[kind](host, sock, None, {
            "type": kind, "chat_id": "chat", "request_id": "fixture", **fields,
        })
        sock.send_json.assert_awaited_once()
        reply = sock.send_json.await_args.args[0]
        assert reply["type"] == "peers:result" and reply["request_id"] == "fixture"
        assert reply["chat_id"] == "chat" and reply["operation"] == "grok:" + op
        return reply

    return SimpleNamespace(call=call, adapter=adapter, load=module.get_grok_integration)


PROFILE = "a" * 32
EPOCH = {"expected_profile_id": PROFILE, "expected_connection_epoch": 7}
PROOF = {"confirmed": True, "review_id": "c" * 48, "expected_profile_id": PROFILE}
PERMISSION = {"binding_id": "binding", "permission_id": "ask", "option_id": "deny"}
DELIVERY = {"peer_id": "peer", "delivery_mode": "inbox", "expected_delivery_mode": "agent_context_prompt"}


@pytest.mark.asyncio
@pytest.mark.parametrize("op,fields", [
    ("setup", {"review": True}),
    ("setup", {**PROOF, "replace_profile_id": ""}),
    ("sessions", {"review": True}),
    ("sessions", PROOF),
    ("launch", {"review": True}),
    ("launch", {"review": True, "session_id": "saved"}),
    ("launch", PROOF),
    ("launch", {"confirmed": False}),
    ("launch", {"review_id": None}),
    ("connect", {**EPOCH, "review": True, "binding_id": "binding", "expected_review_id": "a" * 64}),
    ("connect", PROOF),
    ("connect", {**EPOCH, "disconnect": True, "binding_id": "binding", "expected_controller_id": "other"}),
    ("connect", {"disconnect": True, "binding_id": "binding"}),
    ("permission", {**PERMISSION, **EPOCH, "confirmed": True, "expected_controller_id": "prior"}),
    ("delivery", {**DELIVERY, **EPOCH, "expected_revision": 9, "expected_review_id": "b" * 64}),
])
async def test_no_grok_actions_from_native_reviews_on_a_rollback_host(peers, op, fields):
    reply = await peers.call(op, **fields)
    assert not peers.adapter.method_calls
    peers.load.assert_not_called()
    assert reply["ok"] is False and reply["error"]["commit_state"] == "not_committed"
    assert "native host" in reply["error"]["message"] and "result" not in reply


@pytest.mark.asyncio
@pytest.mark.parametrize("op,fields,method", [
    ("status", {}, "status"),
    ("setup", {"replace_profile_id": "prior"}, "setup"),
    ("sessions", {"cursor": "next"}, "sessions"),
    ("launch", {"session_id": "saved"}, "launch"),
    ("connect", {"binding_id": "binding"}, "connect"),
    ("permission", PERMISSION, "answer_permission"),
    ("delivery", DELIVERY, "set_delivery_mode"),
])
async def test_original_electron_shapes_still_reach_only_the_requested_operation(peers, op, fields, method):
    reply = await peers.call(op, **fields)
    assert reply["ok"] is True and reply["result"] == {"mock": method}
    assert len(peers.adapter.method_calls) == 1
    if op == "delivery":
        peers.adapter.set_delivery_mode.assert_called_once_with("chat", "peer", "inbox", expected="agent_context_prompt")

"""Legacy pairing commands must not consume a native window's approval."""

from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest

import ws_surface


CLIENT = "83d39f13-f116-4ae5-9c9f-3a9d2f3b50d6"
REVIEW = {"expected_pairing_guard": "d" * 64, "confirmed": True, "client_request_id": CLIENT}
ACTIONS = ("approve", "deny", "revoke")
STATE = {"type": "messaging:gateway", "pairing_deny_supported": True}


@pytest.fixture
def pairing():
    handlers = {}

    def on(*names):
        def register(handler):
            handlers.update(dict.fromkeys(names, handler))
            return handler
        return register

    ws_surface.register(on)
    gateway = Mock()
    gateway.public_state.return_value = STATE
    host = SimpleNamespace(gateway=gateway, hub=AsyncMock())

    async def send(action, **fields):
        kind = "messaging:get" if action == "get" else "messaging:pairing:" + action
        msg = {"type": kind, **fields}
        if action != "get":
            msg.update(platform="telegram", user_id="12345")
            if action != "revoke":
                msg["request_id"] = "pending-1"
        socket = AsyncMock()
        await handlers[kind](host, socket, None, msg)
        return [call.args[0] for call in socket.send_json.await_args_list]

    return SimpleNamespace(send=send, host=host)


@pytest.mark.asyncio
@pytest.mark.parametrize("action", ACTIONS)
async def test_native_guard_is_never_ignored_on_rollback(pairing, action):
    for decision in (REVIEW, {"confirmed": False}, *({k: None} for k in REVIEW)):
        replies = await pairing.send(action, **decision)
        assert not pairing.host.gateway.mock_calls
        pairing.host.hub.broadcast.assert_not_called()
        response, = replies
        assert response["type"] == "messaging:error" and response["error"]
        if decision.get("client_request_id"):
            assert response["client_request_id"] == CLIENT


@pytest.mark.asyncio
@pytest.mark.parametrize("action", ACTIONS)
async def test_unguarded_electron_pairing_still_uses_the_pending_identity(pairing, action):
    assert await pairing.send(action) == []
    called = getattr(pairing.host.gateway, action + "_pairing")
    if action == "revoke":
        called.assert_called_once_with("telegram", "12345")
    else:
        called.assert_called_once_with("telegram", "pending-1", user_id="12345")
    pairing.host.hub.broadcast.assert_awaited_once_with(STATE)


@pytest.mark.asyncio
async def test_correlated_messaging_read_remains_available(pairing):
    assert await pairing.send("get", client_request_id=CLIENT) == [STATE]
    pairing.host.gateway.public_state.assert_called_once_with()
    pairing.host.hub.broadcast.assert_not_called()


@pytest.mark.asyncio
async def test_invalid_correlation_cannot_reach_an_adapter_or_return_an_identifier(pairing):
    replies = await pairing.send("approve", client_request_id="stale")
    assert not pairing.host.gateway.mock_calls
    response, = replies
    assert response["type"] == "messaging:error" and "client_request_id" not in response

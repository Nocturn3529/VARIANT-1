from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest

import ws_provider_recovery as handler


@pytest.mark.asyncio
@pytest.mark.parametrize("extra", [
    {"edit_id": None}, {"approved": False}, {"review_id": ""}, {"review": {}},
    {"edit_id": "e" * 32, "approved": True}, {"edit_id": "e" * 32, "approved": False}, {},
])
async def test_only_ordinary_electron_routing_saves_reach_the_python_writer(monkeypatch, extra):
    callbacks = {}

    def on(*names):
        def register(fn):
            callbacks.update(dict.fromkeys(names, fn))
            return fn
        return register

    handler.register(on)
    assert not callbacks.keys() & {"provider-recovery:edit", "provider-recovery:confirm"}
    server = SimpleNamespace(router=object())
    socket = AsyncMock()
    config = {"enabled": True, "max_attempts": 4, "max_wait_seconds": 60, "fallback_routes": [],
              "auxiliary_routes": {"vision": []}}
    receipt = {"config": config, "revision": "b" * 64}
    save = Mock(return_value=receipt)
    monkeypatch.setattr(handler.settings, "save", save)
    command = {"type": "provider-recovery:set", "request_id": "save", "expected_revision": "a" * 64,
               "config": config, **extra}
    await callbacks[command["type"]](server, socket, None, command)
    socket.send_json.assert_awaited_once()
    reply = socket.send_json.await_args.args[0]
    envelope = {"type": "provider-recovery:result", "operation": "set", "request_id": "save"}
    if extra:
        save.assert_not_called()
        assert reply == {**envelope, "ok": False, "error": {
            "code": "invalid_routing_setting", "message": "Review provider recovery settings in the current app.",
        }}
    else:
        save.assert_called_once_with(server.router, command)
        assert reply == {**envelope, "ok": True, "result": receipt}

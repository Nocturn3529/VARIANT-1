"""Only the native host can apply a reviewed model change."""

from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

import ws_local_models


MODEL = "local_" + "a" * 24
REQUEST = "27fcd416-35f5-4b3b-83ec-81554588b5f4"
GUARDS = {
    "activate": {"expected_current_model": "/synthetic/current.gguf",
                 "expected_file_identity": "1" * 64, "expected_instance": "2" * 64},
    "eject": {"expected_instance": "2" * 64},
}


@pytest.fixture
def models():
    handlers = {}

    def on(*names):
        def register(handler):
            handlers.update(dict.fromkeys(names, handler))
            return handler
        return register

    ws_local_models.register(on)
    library = AsyncMock()
    library.snapshot.return_value = {"installed": []}
    library.activate.return_value = library.eject.return_value = {"pending": False}

    async def call(operation, **fields):
        socket = AsyncMock()
        kind = "local-models:" + operation
        message = {"type": kind, "request_id": REQUEST, **fields}
        if operation == "activate":
            message["model_id"] = MODEL
        await handlers[kind](SimpleNamespace(local_models=library), socket, None, message)
        socket.send_json.assert_awaited_once()
        result = socket.send_json.await_args.args[0]
        assert result["type"] == "local-models:result"
        assert result["request_id"] == REQUEST and result["operation"] == operation
        return result

    return SimpleNamespace(call=call, library=library)


@pytest.mark.asyncio
@pytest.mark.parametrize("operation", GUARDS)
async def test_python_never_applies_a_review_for_another_engine(models, operation):
    fields = GUARDS[operation]
    cold = {**fields, "expected_instance": ""}
    if operation == "activate":
        cold["expected_current_model"] = ""
    for guard in (fields, cold, *({k: None} for k in GUARDS["activate"])):
        reply = await models.call(operation, **guard)
        assert not models.library.mock_calls
        assert reply["ok"] is False and reply["error"]["code"] and "result" not in reply


@pytest.mark.asyncio
async def test_original_electron_commands_and_passive_reads(models):
    assert (await models.call("get"))["ok"] is True
    models.library.snapshot.assert_awaited_once_with()
    assert (await models.call("activate"))["ok"] is True
    models.library.activate.assert_awaited_once_with(MODEL)
    assert (await models.call("eject"))["ok"] is True
    models.library.eject.assert_awaited_once_with()

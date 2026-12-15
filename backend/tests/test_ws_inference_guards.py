"""Dispatch guarded recipe messages against inert Python service stubs."""

from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest

import ws_inference_platform


INSTANCE = "3" * 64
STAMP = 1_900_000_000.125
RECIPE = {"id": "sample", "name": "Demo", "model_path": "synthetic.gguf",
          "runtime_id": "llamacpp", "autostart": False}
COMMANDS = [
    ("recipe:save", {"recipe": RECIPE}, {"expected_updated_at": STAMP}, "save"),
    ("recipe:remove", {"id": "sample"}, {"expected_updated_at": STAMP}, "remove"),
    ("recipe:launch", {"id": "sample"}, {"expected_updated_at": STAMP}, "start_launch"),
    ("runtime:evict", {"id": "sample"}, {"expected_instance": INSTANCE}, "evict"),
    ("runtime:restart", {"id": "sample"}, {"expected_updated_at": STAMP, "expected_instance": INSTANCE}, "restart"),
]


@pytest.fixture
def recipes():
    handlers = {}

    def on(kind):
        def put(handler):
            handlers[kind] = handler
            return handler
        return put

    ws_inference_platform.register(on)
    service = Mock()
    service.save.return_value = RECIPE
    service.remove.return_value = True
    service.start_launch.return_value = {"job_id": "mock"}
    service.list.return_value = {"type": "inference:recipes"}
    service.evict = AsyncMock()
    service.restart = AsyncMock(return_value={"job_id": "mock"})
    service.cancel_launch = AsyncMock(return_value=False)
    host = SimpleNamespace(runtime_recipes=service)

    async def call(name, fields):
        kind = "inference:" + name
        socket = SimpleNamespace(send_json=AsyncMock())
        await handlers[kind](host, socket, None, {"type": kind, "request_id": "fixture", **fields})
        return [item.args[0] for item in socket.send_json.await_args_list]

    return SimpleNamespace(call=call, service=service)


@pytest.mark.asyncio
@pytest.mark.parametrize("name,fields,guard,method", COMMANDS)
async def test_late_recipe_actions_cannot_change_another_model_or_process(recipes, name, fields, guard, method):
    for marker in (guard, {key: None for key in guard}, {"expected_instance": ""}, {"expected_proof": None}):
        replies = await recipes.call(name, {**fields, **marker})
        getattr(recipes.service, method).assert_not_called()
        assert not recipes.service.mock_calls
        reply, = replies
        assert reply["type"] == "error" and reply["request_id"] == "fixture"
        assert reply["operation"] == "inference:" + name and reply["error"] == "native_host_required"


@pytest.mark.asyncio
@pytest.mark.parametrize("name,fields,guard,method", COMMANDS)
async def test_unmarked_recipe_handlers_keep_the_original_contract(recipes, name, fields, guard, method):
    replies = await recipes.call(name, fields)
    assert replies and replies[0]["type"] != "error"
    getattr(recipes.service, method).assert_called_once()


@pytest.mark.asyncio
@pytest.mark.parametrize("key", ["expected_proof", "proof", "checked_proof", "id", "expected_instance"])
async def test_reviewed_cancellation_never_reaches_legacy_service(recipes, key):
    for value in ("3" * 64, None):
        reply, = await recipes.call("recipe:cancel", {"job_id": "prior-job", key: value})
        assert reply == {"type": "error", "request_id": "fixture",
                         "operation": "inference:recipe:cancel", "error": "native_host_required"}
        assert not recipes.service.mock_calls


@pytest.mark.asyncio
async def test_cancellation_still_checks_its_specific_legacy_job(recipes):
    replies = await recipes.call("recipe:cancel", {"job_id": "prior-job"})
    recipes.service.cancel_launch.assert_awaited_once_with(expected_job_id="prior-job")
    assert replies[0] == {"type": "inference:recipe:cancelled", "cancelled": False}

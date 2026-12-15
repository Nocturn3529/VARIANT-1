"""Native-only approval fields cannot become unguarded compatibility commands."""

from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest

import ws_automations


@pytest.fixture
def handlers():
    routes = {}

    def on(*kinds):
        def register(handler):
            routes.update(dict.fromkeys(kinds, handler))
            return handler
        return register

    ws_automations.register(on)
    return routes


@pytest.mark.asyncio
@pytest.mark.parametrize("action", ["add", "update", "remove", "run", "run:get"])
@pytest.mark.parametrize("key,value", [
    ("expected_definition", "a" * 64), ("definition_revision", None), ("checked_definition", ""),
    ("approved", False), ("confirmed", True), ("review", {}), ("review_id", ""), ("expected_epoch", 0),
])
async def test_legacy_routes_refuse_review_fields_before_dispatch(handlers, action, key, value):
    socket = SimpleNamespace(send_json=AsyncMock())
    kind = "automation:" + action
    msg = {"type": kind, "request_id": "request", "id": "inactive", key: value}
    await handlers[kind](None, socket, None, msg)
    socket.send_json.assert_awaited_once_with({
        "type": "automation:error", "action": action.split(":")[0],
        "request_id": "request", "error": "automation_confirmation_invalid",
    })


@pytest.mark.asyncio
async def test_unmarked_editor_and_receipt_calls_remain_compatible(handlers):
    socket = SimpleNamespace(send_json=AsyncMock())
    job = SimpleNamespace(job_id="job", status="queued")
    workflows = SimpleNamespace(cancel_automation=Mock(), run_automation=AsyncMock(),
                                manual_automation_job=Mock(side_effect=[None, job, job]))
    runtime = SimpleNamespace(workflows=workflows, session_runtimes=None, kernel=None)
    store = Mock()
    store.list.return_value = []
    store.get.return_value = {"id": "inactive"}
    srv = SimpleNamespace(automations=store, require_runtime=lambda: runtime, hub=SimpleNamespace(broadcast=AsyncMock()),
                          automation_ports=lambda: SimpleNamespace(agent=SimpleNamespace(delete_worker_runtime=None)))
    for action, fields in [
        ("update", {"prompt": "Revised", "misfire_policy": "skip"}), ("run", {}),
        ("run:get", {}), ("remove", {}),
    ]:
        kind = "automation:" + action
        msg = {"type": kind, "id": "inactive", "request_id": "request", **fields}
        await handlers[kind](srv, socket, None, msg)
        result = socket.send_json.await_args.args[0]
        assert result["type"] == "automation:accepted" and result["action"] == action.split(":")[0]
    store.update.assert_called_once_with("inactive", {"prompt": "Revised", "misfire_policy": "skip"})
    workflows.run_automation.assert_awaited_once_with({"id": "inactive"}, trigger_source="manual", request_id="request")
    store.remove.assert_called_once_with("inactive")
    workflows.cancel_automation.assert_called_once_with("inactive", reason="automation_deleted")

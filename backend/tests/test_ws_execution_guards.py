"""A rollback host must never drop guards from pending native execution commands."""

from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest

from tests.test_ws_execution import command


MUTATIONS = (
    "terminal:resize", "terminal:open", "terminal:write", "terminal:signal",
    "terminal:attach", "terminal:detach", "terminal:close",
    "process:start", "process:write", "process:signal", "process:stop", "process:wait",
)


@pytest.fixture
def execution():
    record = SimpleNamespace(
        owner=SimpleNamespace(scope="scope"), cols=80, rows=24,
        to_dict=lambda: {"id": "demo", "pid": 77, "revision": 9},
    )
    service = Mock()
    service.get.return_value = service.read.return_value = service.logs.return_value = record
    service.input_status.return_value = []
    return SimpleNamespace(
        repository=SimpleNamespace(get_terminal_for_chat=Mock(return_value=record),
                                   get_process_for_chat=Mock(return_value=record)),
        terminals=service, processes=service, open_terminal=AsyncMock(return_value=record),
        start_process=AsyncMock(return_value=record), close_terminal=AsyncMock(),
        stop_process=AsyncMock(return_value=record),
    )


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", MUTATIONS)
async def test_python_rollback_never_discards_native_effect_guards(execution, tmp_path, kind):
    family, operation = kind.split(":")
    common = {family + "_id": "demo", "cols": 103, "rows": 28, "data": "hello\r",
              "command": ["fixture"], "cwd": str(tmp_path), "name": "interrupt", "force": True}
    for guard in ({"expected_pid": 75, "expected_revision": 8, "approved": True},
                  {"expected_pid": 77, "expected_revision": 9},
                  {"expected_pid": None}, {"expected_revision": 0},
                  {"approved": False}, {"approved": True}):
        reply = await command(execution, kind, **common, **guard)
        assert reply["type"] == f"{family}:rejected", (kind, guard, reply)
        assert reply["schema"] == "variant1.execution-command.v1"
        assert reply["chat_id"] == "A" and reply["request_id"] == "request"
        assert reply["operation"] == operation and "result" not in reply
        assert reply["reason_code"] == "ExecutionGuardUnsupported" and "native" in reply["error"]
    execution.repository.get_terminal_for_chat.assert_not_called()
    execution.repository.get_process_for_chat.assert_not_called()
    assert not execution.terminals.mock_calls
    for method in (execution.start_process, execution.open_terminal, execution.close_terminal, execution.stop_process):
        method.assert_not_called()


@pytest.mark.asyncio
async def test_unmarked_electron_commands_keep_their_legacy_contract(execution):
    reply = await command(execution, "terminal:resize", terminal_id="demo", cols=93, rows=27)
    assert reply["type"] == "terminal:accepted" and reply["operation"] == "resize"
    execution.terminals.resize.assert_called_once_with("demo", cols=93, rows=27)
    reply = await command(execution, "terminal:write", terminal_id="demo", data="plain")
    assert reply["type"] == "terminal:accepted" and reply["result"]["chat_id"] == "A"
    execution.terminals.write.assert_called_once_with("demo", "plain")
    reply = await command(execution, "process:stop", process_id="demo", force=True)
    assert reply["type"] == "process:accepted" and reply["result"]["id"] == "demo"
    execution.stop_process.assert_awaited_once_with("demo", force=True)


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ("terminal:get", "terminal:read", "process:get", "process:logs"))
async def test_metadata_and_output_reads_are_unchanged(execution, kind):
    family, operation = kind.split(":")
    reply = await command(execution, kind, **{family + "_id": "demo"}, expected_pid=None)
    assert reply["type"] == f"{family}:accepted" and reply["operation"] == operation
    assert reply["result"]["id"] == "demo"

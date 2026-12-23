"""The notebook inventory display must identify the exact live cell it controls."""

import asyncio

import pytest

import ws_dispatch
from tests.test_kernel_runtime import kernel_stack
from tests.test_ws_kernel import _stack, _WebSocket


async def command(server, session, kind, **fields):
    ws = _WebSocket()
    request = {"type": "kernel:" + kind, "request_id": "check-" + kind, "chat_id": "chat-a", **fields}
    await ws_dispatch.HANDLERS[request["type"]](server, ws, session, request)
    response, = ws.messages
    assert response["request_id"] == request["request_id"]
    return response


@pytest.mark.asyncio
@pytest.mark.parametrize("kind,fields", [
    ("restart", {"generation": False}),
    ("restart", {"generation": 0}),
    ("restart", {"generation": 1, "session_id": "other"}),
    ("interrupt", {"generation": True, "execution_id": "id"}),
    ("interrupt", {"execution_id": "id"}),
    ("interrupt", {"generation": 1}),
    ("interrupt", {"generation": 1, "execution_id": ""}),
    ("interrupt", {"generation": 1, "execution_id": ["id"]}),
])
async def test_partial_or_conflicting_notebook_identity_cannot_control_a_kernel(kind, fields):
    server, session, manager = _stack()
    response = await command(server, session, kind, **fields)
    assert response["type"] == "kernel:rejected"
    assert manager.calls == []


@pytest.mark.asyncio
async def test_stale_cell_and_kernel_commands_leave_current_cell_untouched(kernel_stack, tmp_path):
    manager, runtimes, _ = kernel_stack
    server, session, _ = _stack()
    server._test_runtime.kernel = manager
    runtimes.ensure_runtime("chat-a", is_new=True)
    marker = tmp_path / "entered"
    task = asyncio.create_task(manager.execute(
        chat_id="chat-a", code=f"from pathlib import Path; import time; Path({str(marker)!r}).touch(); time.sleep(30)",
        run_id="run-cell", outer_tool_call_id="cell-control",
    ))
    try:
        async with asyncio.timeout(10):
            while not marker.is_file():
                await asyncio.sleep(.02)
        row, = manager.live_inventory()
        generation = row["generation"]
        current = row["current_cell"]["execution_id"]
        for gen, cell in ((generation + 1, current), (generation, "stale-cell")):
            response = await command(server, session, "interrupt", generation=gen, execution_id=cell)
            assert response["result"]["status"] == "superseded"
            assert not task.done()
        response = await command(server, session, "restart", generation=generation + 1)
        assert response["result"]["status"] == "superseded"
        assert not task.done()
        response = await command(server, session, "interrupt", generation=generation, execution_id=current)
        assert response["result"]["status"] == "requested"
        assert response["result"]["execution_ids"] == [current]
        await asyncio.wait_for(task, 12)
    finally:
        if not task.done():
            task.cancel()
        await asyncio.gather(task, return_exceptions=True)
        await manager.shutdown()

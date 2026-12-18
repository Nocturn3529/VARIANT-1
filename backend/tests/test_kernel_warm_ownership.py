"""A live kernel keeps its evidence and cannot use a replacement scratch directory."""

import asyncio
import sqlite3
from contextlib import closing
from pathlib import Path

import psutil
import pytest

from kernel_runtime.contracts import KernelUnavailable
from test_kernel_runtime import kernel_stack
from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit, worker_reply
from tests.test_rust_host_kernel_scratch import calculation, move


@pytest.mark.asyncio
@pytest.mark.parametrize("queued", [False, True])
async def test_previous_host_rechecks_live_generation_before_cell_admission(kernel_stack, queued):
    manager, runtimes, _ = kernel_stack
    chat = "warm"
    runtimes.ensure_runtime(chat, is_new=True)

    async def execute(ticket, code):
        return await manager.execute(chat_id=chat, code=code, run_id=ticket, outer_tool_call_id=ticket)

    original = await execute("first", "value = 6 * 7")
    assert original.ok
    lease = manager._leases[chat]
    folder = Path(lease.root)
    prior = manager.cell_ledger.list(chat)
    assert len(prior) == 1 and not manager.cell_ledger.unsettled()
    lock = manager._cell_locks.setdefault(chat, asyncio.Lock())
    blocked = None
    if queued:
        await lock.acquire()
    try:
        if queued:
            blocked = asyncio.create_task(execute("blocked", "value = 0"))
            for _ in range(100):
                if lease.admitted_cells or blocked.done():
                    break
                await asyncio.sleep(0.01)
            assert lease.admitted_cells == 1 and not blocked.done()
        move(folder)
        folder.mkdir()
        marker = folder / "retained"
        marker.write_bytes(b"preserve")
    except BaseException:
        if blocked is not None:
            blocked.cancel()
            await asyncio.gather(blocked, return_exceptions=True)
        raise
    finally:
        if queued:
            lock.release()
    with pytest.raises(KernelUnavailable, match="scratch"):
        await (blocked if queued else execute("blocked", "value = 0"))
    assert marker.read_bytes() == b"preserve"
    assert manager.cell_ledger.list(chat) == prior and not manager.cell_ledger.unsettled()
    assert manager._leases[chat] is lease and lease.generation == original.generation
    marker.unlink()
    folder.rmdir()
    folder.with_name("original-" + folder.name).rename(folder)
    assert manager.cell_ledger.list(chat) == prior
    result = await execute("fresh", "print(value)")
    assert result.ok and result.output.text().strip() == "42"
    assert result.generation == original.generation


def native_cells(root):
    with closing(sqlite3.connect((root / "kernel-cells.sqlite3").as_uri() + "?mode=ro", uri=True)) as db:
        return [db.execute("SELECT * FROM " + table).fetchall() for table in (
            "kernel_cell_ledger", "kernel_cell_admission", "kernel_generation_watermark",
        )]


@pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
def test_native_refusal_keeps_live_generation_and_never_replays_the_request(tmp_path, provider):
    root = tmp_path / "data" / "astb"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            assert calculation(ws, chat, provider)["text"].strip() == "42"
            [folder] = (root / "kernels").iterdir()
            prior = native_cells(root)
            assert len(prior[0]) == len(prior[1]) == 1 and prior[0][0][1] == prior[1][0][0]
            pid = psutil.Process(host.proc.pid)
            children = set(pid.children(recursive=True))
            assert children
            move(folder)
            folder.mkdir()
            marker = folder / "retained"
            marker.write_bytes(b"preserve")
            provider.tool = {"category": "operate", "code": "blocked = True"}
            submit(ws, chat, "blocked", "second inert calculation")
            run = frame(ws, "start", session_id=chat, ticket_id="blocked")["run_id"]
            assert frame(ws, "done", run_id=run)["status"] == "error"
            frame(ws, "run:settled", run_id=run, durable=True, status="error")
            assert len(provider.calls) == 3
            assert marker.read_bytes() == b"preserve" and native_cells(root) == prior
            assert children == set(pid.children(recursive=True))
            marker.unlink()
            folder.rmdir()
            folder.with_name("original-" + folder.name).rename(folder)
            assert native_cells(root) == prior
            provider.tool = {"category": "operate", "code": "print('blocked' in globals())"}
            submit(ws, chat, "fresh", "independent check")
            finish(ws, chat, "fresh")
            assert worker_reply(provider)["text"].strip() == "False"
            assert children == set(pid.children(recursive=True))
            assert len(provider.calls) == 5
        host.shutdown()
    assert not list((root / "kernels").iterdir())

"""REPL output and cancellation boundaries without a live bridge or user profile."""

import asyncio
from concurrent.futures import ThreadPoolExecutor
import io
import os
import sys
import time
from types import SimpleNamespace

import pytest

from kernel_runtime import repl_worker as repl
from kernel_runtime.repl_protocol import (
    JsonLineWriter, ReplProtocolError, decode_line, event_frame, request_frame,
)


def frames(stream):
    return [decode_line(line) for line in stream.getvalue().splitlines(keepends=True)]


def test_concurrent_short_writes_preserve_each_complete_frame():
    class Pipe(io.BytesIO):
        def write(self, data):
            time.sleep(0)
            return super().write(data[:7])

    stream = Pipe()
    writer = JsonLineWriter(stream)
    events = [event_frame(str(i), "stdout", text="π" * i) for i in range(32)]
    with ThreadPoolExecutor(max_workers=6) as pool:
        list(pool.map(writer.write, events))
    assert sorted(frames(stream), key=lambda row: int(row["id"])) == events


@pytest.mark.parametrize("invalid", [None, 0, -1, True, 1024])
def test_bad_write_count_retires_output_after_partial_frame(invalid):
    class Pipe(io.BytesIO):
        def write(self, data):
            if self.tell():
                return invalid
            return super().write(data[:3])

    stream = Pipe()
    writer = JsonLineWriter(stream)
    with pytest.raises(ReplProtocolError, match="progress"):
        writer.write(event_frame("one", "done"))
    with pytest.raises(ReplProtocolError, match="retired"):
        writer.write(event_frame("two", "done"))
    assert stream.tell() == 3


def test_multibyte_split_flush_stream_change_and_cell_boundary():
    output = io.BytesIO()
    emitter = repl._ProtocolEmitter(output)
    budget = repl._CellStreamBudget(1024)
    cell = None
    context = SimpleNamespace(current_request_id=lambda: cell)
    stdout, stderr = [
        repl._EventTextStream(context, emitter, kind, chunk_bytes=1, budget=budget)
        for kind in ("stdout", "stderr")
    ]
    text = "Aπ京🚀"
    raw = text.encode()
    for index in range(len(raw) + 1):
        cell = str(index)
        emitter.active(cell)
        assert stdout.buffer.write(raw[:index]) == index
        stdout.buffer.flush()
        stderr.buffer.write(b"\xe4")
        stderr.flush()
        stdout.buffer.write(raw[index:])
        stderr.buffer.write(b"\xba\xac")
        budget.finish(cell)
        rows = [row for row in frames(output) if row["id"] == cell]
        for kind, expected in [("stdout", text), ("stderr", "京")]:
            assert "".join(row["text"] for row in rows if row["type"] == kind) == expected
    cell = "unfinished"
    emitter.active(cell)
    stdout.buffer.write(b"\xf0\x9f")
    stderr.buffer.write(b"\xf0")
    budget.finish(cell)
    cell = "next"
    emitter.active(cell)
    stdout.buffer.write(b"next")
    budget.finish(cell)
    assert [row["text"] for row in frames(output) if row["id"] == "unfinished"] == ["�", "�"]
    assert "".join(row["text"] for row in frames(output) if row["id"] == "next") == "next"


def test_background_byte_and_frame_budgets_are_shared_across_origins(monkeypatch):
    output = io.BytesIO()
    monkeypatch.setenv("VARIANT1_KERNEL_STREAM_CELL_BYTES", "300")
    emitter = repl._ProtocolEmitter(output)
    emitter.active("current")
    read, write = os.pipe()
    try:
        os.write(write, b"a" * 285)
    finally:
        os.close(write)
    repl._drain_raw_fd(read, emitter, "stdout", 64)
    for index in range(500):
        emitter.emit("stderr", str(index), text="b" * 9)
    assert sum(len(row["text"]) for row in frames(output)) == 300
    emitter.active("next")
    for index in range(500):
        emitter.emit("stdout", str(index), text="c")
    emitter.emit("stdout", "next", text="live")
    emitter.emit("resource_snapshot", "next", content={})
    emitter.emit("done", "next", status="ok")
    assert sum(row.get("text") == "c" for row in frames(output)) == 256
    assert [row["type"] for row in frames(output)[-3:]] == [
        "stdout", "resource_snapshot", "done",
    ]


@pytest.fixture
def worker(monkeypatch):
    # WorkerContext normally owns __main__ for the lifetime of its process.
    monkeypatch.setitem(sys.modules, "__main__", sys.modules["__main__"])
    monkeypatch.setenv("VARIANT1_KERNEL_GENERATION", "1")
    monkeypatch.setenv("VARIANT1_KERNEL_NONCE", "synthetic")
    stream = io.BytesIO()
    worker = repl.ReplWorker(
        control=io.BytesIO(), protocol=stream, raw_stdout_fd=-1, raw_stderr_fd=-1,
    )
    worker.context.bridge = SimpleNamespace(
        bind_execution_origin=lambda: None, reset_execution_origin=lambda: None,
        _terminate_executions={},
    )
    worker.stream_budget = repl._CellStreamBudget(256)
    return worker, stream


@pytest.mark.parametrize("phase", ["compile", "pre_eval", "sync", "late", "finishing"])
def test_single_terminal_after_targeted_interrupt(worker, monkeypatch, phase):
    kernel, output = worker
    kernel.active_id = "test"
    kernel._active_phase = "executing"
    kernel.in_flight.add("test")

    def interrupt():
        kernel._reader_interrupt(request_frame("stop", "interrupt", target_id="test"))

    def signal(target, task):
        assert target == "test" and task is kernel.active_task
        if phase == "late":
            # Asyncio can settle a task as cancelled even after a normal return.
            task.cancel()
        elif phase != "pre_eval":
            kernel._sigint_handler(2, sys._getframe())

    monkeypatch.setattr(kernel, "_deliver_main_thread_interrupt", signal)
    if phase == "compile":
        compile_cell = repl._compile_cell

        def compile_and_interrupt(*args):
            interrupt()
            return compile_cell(*args)

        monkeypatch.setattr(repl, "_compile_cell", compile_and_interrupt)
    if phase == "pre_eval":
        monkeypatch.setattr(repl, "_retain_cell_source", lambda *_: interrupt())
    if phase == "finishing":
        monkeypatch.setattr(kernel.context, "repair_protected_globals", interrupt)
    kernel.context.namespace["interrupt"] = interrupt
    source = "entered = True\n"
    if phase in {"sync", "late"}:
        source += "interrupt()\n"
    source += "finished = True"
    request = request_frame("test", "execute", code=source, admission={
        "schema": repl._ADMISSION_SCHEMA, "execution_id": "test", "generation": 1,
    })

    async def run():
        kernel.loop = asyncio.get_running_loop()
        kernel.active_task = asyncio.create_task(kernel._execute(request))
        await kernel._settle_active()

    asyncio.run(run())
    done = [row for row in frames(output) if row["type"] == "done"]
    assert [row["id"] for row in done] == ["stop", "test"]
    assert done[0]["result"]["matched"] == (phase != "finishing")
    assert done[1]["status"] == ("ok" if phase == "finishing" else "cancelled")
    assert ("entered" in kernel.context.namespace) == (phase not in {"compile", "pre_eval"})
    assert ("finished" in kernel.context.namespace) == (phase in {"finishing", "late"})
    assert kernel.active_task is None and not kernel.in_flight

"""The opt-in launcher must preserve the real worker and its ownership boundary."""

import asyncio
from contextlib import suppress
import io
import os
import subprocess
import sys
import threading
import time
from types import SimpleNamespace
from uuid import uuid4

import psutil
import pytest

from kernel_runtime import repl_writer
from kernel_runtime.contracts import KernelUnavailable
from kernel_runtime.job_object import KernelJobObject
from kernel_runtime.repl_protocol import ReplProtocolError
from test_kernel_runtime import kernel_stack  # noqa: F401


BINARY = os.environ.get("VARIANT1_RUST_KERNEL_SUPERVISOR")
supervised = pytest.mark.skipif(not BINARY, reason="Set VARIANT1_RUST_KERNEL_SUPERVISOR to a release binary")


async def cell(manager, chat, code):
    return await manager.execute(
        chat_id=chat, code=code, run_id=chat, outer_tool_call_id=uuid4().hex, timeout_s=0,
    )


async def until(predicate, timeout=5):
    async with asyncio.timeout(timeout):
        while not predicate():
            await asyncio.sleep(0.01)


def alive(process):
    try:
        return process.is_running() and process.status() != psutil.STATUS_ZOMBIE
    except psutil.NoSuchProcess:
        return False


async def test_only_matching_supervisor_confirmation_completes_the_write():
    stream = io.BytesIO()
    writer = repl_writer.ReplFrameWriter(stream, pid=0, max_frame_bytes=2048, supervised=True)
    try:
        write = writer.submit("one", "execute", {"code": "pass"})
        await until(lambda: stream.getvalue().endswith(b"\n"))
        with pytest.raises(ReplProtocolError):
            writer.confirm_execution("wrong")
        assert not write.done()
        writer.confirm_execution("one")
        await asyncio.wait_for(asyncio.wrap_future(write), 2)
        with pytest.raises(ReplProtocolError):
            writer.confirm_execution("one")
    finally:
        writer.retire()
        await writer.wait_stopped()


@supervised
async def test_supervisor_preserves_interpreter_identity_state_and_bridge(kernel_stack):
    manager, runtimes, _ = kernel_stack
    chat = "persistent"
    runtimes.ensure_runtime(chat, is_new=True)
    manager.catalog_service.select(chat, "build")
    try:
        first = await cell(manager, chat, """
import asyncio, os
await asyncio.sleep(0)
assert 'VARIANT1_RUST_KERNEL_SUPERVISOR' not in os.environ
answer = 41
print(os.getpid(), os.environ['VARIANT1_KERNEL_PARENT_PID'])
""")
        assert first.ok, first.to_dict()
        status = manager.status(chat)
        worker, supervisor = map(int, first.output.text().split())
        assert worker == status["pid"] != status["supervisor_pid"] == supervisor
        assert os.path.samefile(psutil.Process(supervisor).exe(), BINARY)
        lease = manager._leases[chat]
        assert lease.job.contains_pid(worker) and lease.job.contains_pid(supervisor)
        processes = [psutil.Process(pid) for pid in (worker, supervisor)]
        second = await cell(manager, chat, "print(tools.read_file(path='bridge-Ω'), answer + 1, os.getpid())")
        assert second.ok and second.generation == first.generation
        assert second.output.text().strip() == f"bridge-Ω 42 {worker}"
    finally:
        await manager.shutdown()
    assert not any(map(alive, processes))


@supervised
async def test_wrong_launcher_identity_cannot_fall_back_to_direct_python(kernel_stack, tmp_path, monkeypatch):
    manager, runtimes, _ = kernel_stack
    runtimes.ensure_runtime("mismatch", is_new=True)
    impostor = """
import json, time
print(json.dumps(dict(schema="variant1.kernel-supervisor.v1", type="started", pid=-1)), flush=True)
time.sleep(20)
"""
    monkeypatch.setattr(manager, "supervise_worker", lambda command: [sys.executable, "-c", impostor])
    try:
        with pytest.raises(KernelUnavailable, match="did not identify this launcher"):
            await cell(manager, "mismatch", "open('unintended', 'w').close()")
        assert not (tmp_path / "unintended").exists()
        assert manager.status("mismatch")["state"] == "absent"
    finally:
        await manager.shutdown()


@supervised
@pytest.mark.parametrize("victim", ["pid", "supervisor_pid"])
async def test_disconnect_after_effect_is_never_replayed(kernel_stack, tmp_path, victim):
    manager, runtimes, _ = kernel_stack
    marker = tmp_path / "effect"
    pending = None
    try:
        for chat in ("writer", "peer"):
            runtimes.ensure_runtime(chat, is_new=True)
            assert (await cell(manager, chat, "retained = 42")).ok
        status = manager.status("writer")
        peer = manager.status("peer")
        pending = asyncio.create_task(cell(manager, "writer", """
import time
with open('effect', 'a') as f:
    f.write('once')
time.sleep(30)
"""))
        await until(lambda: marker.exists() and marker.read_text() == "once")
        psutil.Process(status[victim]).kill()
        result = await asyncio.wait_for(pending, 5)
        assert result.hard_restarted and result.status == "unknown_effect", result.to_dict()
        assert result.error_code == "kernel_submission_unconfirmed"
        evidence = manager.execution_history("writer")["items"][-1]
        assert (evidence["status"], evidence["error_code"]) == (result.status, result.error_code)
        untouched = await cell(manager, "peer", "print(retained)")
        assert untouched.ok and untouched.generation == peer["generation"]
        assert untouched.output.text().strip() == "42"
        fresh = await cell(manager, "writer", "print('retained' in globals())")
        assert fresh.ok and fresh.generation > status["generation"]
        assert fresh.output.text().strip() == "False"
        assert marker.read_text() == "once"
    finally:
        if pending is not None and not pending.done():
            pending.cancel()
            await asyncio.gather(pending, return_exceptions=True)
        await manager.shutdown()


@supervised
@pytest.mark.parametrize("terminal", [False, True])
async def test_lost_write_receipt_preserves_only_observed_terminal(
    kernel_stack, tmp_path, monkeypatch, terminal,
):
    manager, runtimes, _ = kernel_stack
    runtimes.ensure_runtime("receipt", is_new=True)
    try:
        original = await cell(manager, "receipt", "retained = 42")
        transport = manager._leases["receipt"].transport
        writer = transport.writer
        pipe, deliver = writer._stream, transport._deliver
        witnessed = threading.Event()

        def observe(event):
            deliver(event)
            if event.get("type") == ("done" if terminal else "stdout"):
                witnessed.set()

        def flush():
            pipe.flush()
            # Start the missing-receipt clock only after the selected worker event.
            if writer._awaiting is not None:
                assert witnessed.wait(10)

        monkeypatch.setattr(transport, "_deliver", observe)
        monkeypatch.setattr(writer, "_stream", SimpleNamespace(write=pipe.write, flush=flush))
        monkeypatch.setattr(writer, "confirm_execution", lambda request_id: None)
        monkeypatch.setattr(repl_writer, "_SUPERVISOR_WRITE_TIMEOUT_S", 0.5)
        code = "with open('written', 'a') as f: f.write('once')\n"
        code += "print(retained, flush=True)\n"
        if not terminal:
            code += "import time\ntime.sleep(30)"
        result = await asyncio.wait_for(cell(manager, "receipt", code), 15)
        assert witnessed.is_set()
        assert result.hard_restarted
        if terminal:
            assert result.ok and result.reply_status == "ok" and result.output.text().strip() == "42"
        else:
            assert result.status == "unknown_effect" and result.error_code == "kernel_submission_unconfirmed"
        successor = await cell(manager, "receipt", "pass")
        assert successor.ok and successor.generation > original.generation
        assert (tmp_path / "written").read_text() == "once"
    finally:
        await manager.shutdown()


@supervised
@pytest.mark.parametrize("victim", ["pid", "supervisor_pid"])
async def test_idle_disconnect_reclaims_descendants_without_another_call(kernel_stack, victim):
    manager, runtimes, _ = kernel_stack
    runtimes.ensure_runtime("idle", is_new=True)
    try:
        result = await cell(manager, "idle", """
import subprocess, sys
sleeper = subprocess.Popen([getattr(sys, '_base_executable', sys.executable),
                            '-c', 'import time; time.sleep(30)'])
print(sleeper.pid)
""")
        assert result.ok, result.to_dict()
        status = manager.status("idle")
        descendant = int(result.output.text().strip())
        assert manager._leases["idle"].job.contains_pid(descendant)
        tree = [psutil.Process(pid) for pid in (status["pid"], status["supervisor_pid"], descendant)]
        psutil.Process(status[victim]).kill()
        await until(lambda: "idle" not in manager._leases and not any(map(alive, tree)))
    finally:
        await manager.shutdown()


@supervised
@pytest.mark.skipif(os.name == "nt", reason="Windows assigns a suspended process")
async def test_no_interpreter_before_ownership(kernel_stack, monkeypatch):
    manager, runtimes, _ = kernel_stack
    runtimes.ensure_runtime("boot", is_new=True)
    children = []

    def reject(self, process):
        time.sleep(0.1)
        children.extend(psutil.Process(process.pid).children())
        raise OSError("fixture rejected ownership")

    monkeypatch.setattr(KernelJobObject, "assign", reject)
    try:
        with pytest.raises(KernelUnavailable, match="fixture rejected ownership"):
            await cell(manager, "boot", "raise AssertionError()")
        assert children == []
    finally:
        await manager.shutdown()
        for child in children:
            with suppress(psutil.NoSuchProcess):
                child.kill()


@supervised
@pytest.mark.skipif(os.name == "nt", reason="POSIX session and parent PID contract")
@pytest.mark.parametrize("failure", ["stdin_closed", "parent_exited"])
async def test_host_loss_reaps_worker_and_grandchild_even_when_signals_race(tmp_path, failure):
    host_source = """
import os, subprocess, sys
os.environ['VARIANT1_KERNEL_PARENT_PID'] = str(os.getpid())
launcher = subprocess.Popen([sys.argv[1], '--', sys.executable, '-c', sys.argv[2]],
                            start_new_session=True, stdout=subprocess.DEVNULL)
print(launcher.pid, flush=True)
launcher.wait(timeout=20)
"""
    worker_source = """
import subprocess, sys, time
child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(30)'])
time.sleep(30)
"""
    gate = tmp_path / "gate"
    gate.write_text("owned")
    read_end, write_end = os.pipe()
    host = None
    tree = []
    try:
        host = await asyncio.create_subprocess_exec(
            sys.executable, "-c", host_source, BINARY, worker_source, cwd=tmp_path,
            stdin=read_end, stdout=subprocess.PIPE,
            env={**os.environ, "VARIANT1_KERNEL_GATE_FILE": str(gate),
                 "VARIANT1_KERNEL_GATE_TOKEN": "owned"},
        )
        pid = int(await asyncio.wait_for(host.stdout.readline(), 5))
        launcher = psutil.Process(pid)
        tree.append(launcher)
        await until(lambda: len(launcher.children(recursive=True)) == 2)
        tree.extend(launcher.children(recursive=True))
        assert len(tree) == 3 and all(os.getsid(p.pid) == pid for p in tree)
        if failure == "stdin_closed":
            # Parent is still alive and waiting for the supervisor.
            os.close(write_end)
            write_end = None
        else:
            # The test still owns the pipe, so EOF cannot reveal parent loss.
            host.kill()
        await until(lambda: not any(map(alive, tree)))
        await asyncio.wait_for(host.wait(), 3)
    finally:
        os.close(read_end)
        if write_end is not None:
            os.close(write_end)
        for process in reversed(tree):
            with suppress(psutil.NoSuchProcess):
                process.kill()
        if host is not None and host.returncode is None:
            with suppress(ProcessLookupError):
                host.kill()
            await host.wait()

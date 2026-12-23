from __future__ import annotations

import asyncio
import os
import sys
from types import SimpleNamespace
from unittest.mock import AsyncMock

import psutil
import pytest

import host_adapter
import lifecycle
import server_lifespan
import ws_dispatch
from host_lifecycle_service import LifecycleService
from model_runtime import hardware


@pytest.mark.parametrize("adapter", [False, True])
def test_inherited_web_concurrency_keeps_probe_subprocess_support(server, monkeypatch, tmp_path, adapter):
    results = []

    async def serve(service, sockets):
        reply = await hardware._probe_output(
            [sys._base_executable, "-I", "-c", "print('probe')"], timeout=10,
        )
        results.append(reply.strip())
        service.started = True

    monkeypatch.setenv("WEB_CONCURRENCY", "2")
    monkeypatch.setattr(server.uvicorn.Server, "serve", serve)
    monkeypatch.setattr(server, "publish_bridge", lambda *args: SimpleNamespace(close=lambda: None))
    monkeypatch.setattr(sys, "argv", ["server.py", "--port-file", str(tmp_path / "backend.json")])
    if adapter:
        monkeypatch.setattr(ws_dispatch, "HANDLERS", ws_dispatch.HANDLERS.copy())
        with (tmp_path / "announcement").open("wb") as channel:
            config = dict(port=1, host_pid=os.getpid(), private_key="fixture")
            assert host_adapter.serve(
                (os.dup(channel.fileno()), config), app=server.app, host=server.APP, runtime={},
                bind_socket=server._bind_server_socket, publish_bridge=server.publish_bridge,
            ) == 0
    else:
        assert server.main() == 0
    assert results == ["probe"]


@pytest.mark.asyncio
@pytest.mark.parametrize("command", ["nvidia-smi", "powershell.exe"])
async def test_shutdown_reaps_the_active_hardware_probe_before_service_teardown(monkeypatch, tmp_path, command):
    monkeypatch.setattr(hardware, "platform", SimpleNamespace(system=lambda: "Windows"))
    monkeypatch.setattr(hardware, "shutil", SimpleNamespace(
        which=lambda name: name if command == "nvidia-smi" else None,
    ))
    loop = asyncio.get_running_loop()
    spawn = loop.subprocess_exec
    children = []
    started = tmp_path / "started"

    async def launch(factory, program, *args, **kwargs):
        assert program == command
        # A Windows venv launcher would introduce another process between the
        # probe and the sleeping child, unlike the direct commands under test.
        child, output = await spawn(
            factory, sys._base_executable, "-I", "-c",
            "import sys, time; open(sys.argv[1], 'xb').close(); time.sleep(60)", str(started), **kwargs,
        )
        children.append((child, psutil.Process(child.get_pid())))
        return child, output

    monkeypatch.setattr(loop, "subprocess_exec", launch)
    runtime = SimpleNamespace()
    host = SimpleNamespace(require_runtime=lambda: runtime)
    runtime.lifecycle = LifecycleService(host)
    worker = asyncio.create_task(server_lifespan.start_optional_services(host))

    async def teardown():
        assert worker.cancelled()
        assert len(children) == 1
        child, process = children[0]
        assert child.get_returncode() is not None and not process.is_running()

    lifespan = lifecycle.make_lifespan(
        runtime={}, auth_token=lambda: "", version="fixture",
        start_workers=lambda: [worker], shutdown=teardown,
    )
    try:
        async with lifespan(None):
            async with asyncio.timeout(10):
                while not children or not started.exists():
                    await asyncio.sleep(.01)
            assert children[0][1].is_running()
        assert not hasattr(host, "hardware") and not getattr(host, "startup_failures", [])
    finally:
        for child, _ in children:
            child.close()


@pytest.mark.asyncio
async def test_probe_timeout_still_reaps_the_child(monkeypatch):
    loop = asyncio.get_running_loop()
    spawn = loop.subprocess_exec
    children = []

    async def launch(*args, **kwargs):
        child, output = await spawn(*args, **kwargs)
        children.append(child)
        return child, output

    monkeypatch.setattr(loop, "subprocess_exec", launch)
    try:
        with pytest.raises(TimeoutError):
            await hardware._probe_output(
                [sys._base_executable, "-I", "-c", "import time; time.sleep(60)"], timeout=0.05,
            )
        assert len(children) == 1 and children[0].get_returncode() is not None
    finally:
        for child in children:
            child.close()


def test_completed_detection_preserves_the_report_and_command_limits(monkeypatch):
    monkeypatch.setattr(hardware, "platform", SimpleNamespace(system=lambda: "Windows"))
    monkeypatch.setattr(hardware, "shutil", SimpleNamespace(which=lambda name: name))
    monkeypatch.setattr(hardware, "_total_ram_mb", lambda: 16384)
    monkeypatch.setattr(hardware, "_runtime_backends", lambda: ["cuda", "cpu"])
    probe = AsyncMock(side_effect=[
        "NVIDIA Fixture, 12288\n",
        '{"Name":"Display Fixture","AdapterRAM":2147483648,"DriverVersion":"1"}',
    ])
    monkeypatch.setattr(hardware, "_probe_output", probe)
    report = hardware.detect_hardware()
    assert [(c.args[0][0], c.kwargs["timeout"]) for c in probe.await_args_list] == [
        ("nvidia-smi", 10), ("powershell.exe", 8),
    ]
    assert report["gpu"] == "NVIDIA Fixture" and report["vram_mb"] == 12288
    assert report["tier"] == 1 and report["recommended_backend"] == "cuda"
    assert report["display_adapters"] == [{"name": "Display Fixture", "vram_mb": 2048, "driver": "1"}]


def test_cancellation_during_probe_start_waits_for_exit_on_server_loop(monkeypatch):
    import uvicorn

    async def run():
        children = []

        class CancelOnStart(hardware._ProbeOutput):
            def connection_made(self, transport):
                children.append((transport, self.closed))
                task.cancel()

        monkeypatch.setattr(hardware, "_ProbeOutput", CancelOnStart)
        task = asyncio.create_task(hardware._probe_output(
            [sys._base_executable, "-I", "-c", "import time; time.sleep(10)"], timeout=5,
        ))
        try:
            with pytest.raises(asyncio.CancelledError):
                await task
            (child, closed), = children
            assert child.get_returncode() is not None and closed.done()
        finally:
            for child, closed in children:
                child.close()
                await asyncio.wait_for(asyncio.shield(closed), 3)

    config = uvicorn.Config(None, workers=1, log_config=None)
    asyncio.run(run(), loop_factory=config.get_loop_factory())


@pytest.mark.asyncio
async def test_cancellation_during_timeout_cleanup_still_waits_for_exit(monkeypatch):
    loop = asyncio.get_running_loop()
    closed = loop.create_future()
    close_started = asyncio.Event()

    async def launch(*args, **kwargs):
        return SimpleNamespace(close=close_started.set), SimpleNamespace(closed=closed)

    monkeypatch.setattr(loop, "subprocess_exec", launch)
    task = asyncio.create_task(hardware._probe_output(["fixture"], timeout=0.01))
    await asyncio.wait_for(close_started.wait(), 2)
    task.cancel()
    await asyncio.sleep(0)
    reaping = not task.done()
    closed.set_result(None)
    with pytest.raises(asyncio.CancelledError):
        await task
    assert reaping

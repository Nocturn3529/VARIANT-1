"""Electron can exit before its detached backend has finished shutting down."""

import asyncio
import errno
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import time
from types import SimpleNamespace
from unittest.mock import AsyncMock

from fastapi.testclient import TestClient
import psutil
import pytest

import lifecycle
from tests.support.websocket import receive_until


@pytest.mark.parametrize("replacement", [False, True])
@pytest.mark.asyncio
async def test_desktop_exit_requests_one_shutdown_and_preserves_new_owner(tmp_path, replacement, monkeypatch):
    port_file = tmp_path / "backend.json"
    server = SimpleNamespace(started=True, should_exit=False)
    shutdown = AsyncMock()
    with subprocess.Popen(
        [sys.executable, "-c", "import sys; sys.stdin.read()"], stdin=subprocess.PIPE,
    ) as owner:
        # The fixture's UI was launched after pytest but before this lifespan.
        monkeypatch.setattr(lifecycle, "_process_started_at", time.time)
        runtime = dict(server=server, port_file=str(port_file), ui_pid=owner.pid, instance_id="first")
        lifespan = lifecycle.make_lifespan(
            runtime=runtime, auth_token=lambda: "fixture", version="test",
            start_workers=lambda: [], shutdown=shutdown,
        )
        async with lifespan(None):
            assert json.loads(port_file.read_text())["ui_pid"] == owner.pid
            await asyncio.sleep(0)
            assert not server.should_exit
            if replacement:
                lifecycle.write_port_file(str(port_file), {"pid": os.getpid(), "instance_id": "next"})
            owner.communicate(timeout=5)
            async with asyncio.timeout(4):
                while not server.should_exit:
                    await asyncio.sleep(.05)
            assert not shutdown.called
    shutdown.assert_awaited_once()
    assert not runtime["ready"]
    if replacement:
        assert json.loads(port_file.read_text())["instance_id"] == "next"
    else:
        assert not port_file.exists()


@pytest.mark.asyncio
async def test_already_gone_ui_cannot_overwrite_next_launch(tmp_path, monkeypatch):
    port_file = tmp_path / "backend.json"
    port_file.write_text("new owner")
    monkeypatch.setattr(lifecycle, "_ui_alive", lambda *_: False)
    start = AsyncMock()
    lifespan = lifecycle.make_lifespan(
        runtime=dict(port_file=str(port_file), ui_pid=500, instance_id="old"),
        auth_token=lambda: "fixture", version="test", start_workers=start, shutdown=AsyncMock(),
    )
    with pytest.raises(RuntimeError, match="exited before backend startup"):
        async with lifespan(None):
            pytest.fail("backend started without its desktop")
    start.assert_not_called()
    assert port_file.read_text() == "new owner"


def test_ui_identity_distinguishes_pid_reuse_from_inspection_failures(monkeypatch):
    pid = os.getpid()
    assert lifecycle._ui_alive(pid, psutil.Process().create_time() - 1) is False

    def inaccessible(_):
        raise psutil.AccessDenied()

    monkeypatch.setattr(psutil, "Process", inaccessible)
    assert lifecycle._ui_alive(pid, None) is None
    assert lifecycle.desktop_ui_pid({}) is None
    assert lifecycle.desktop_ui_pid({"VARIANT1_UI_PID": "-1"}) is None


@pytest.mark.parametrize("platform,code,disconnected", [
    ("win32", errno.EINVAL, True),
    ("win32", errno.ENOSPC, False),
    ("darwin", errno.EINVAL, False),
    ("linux", errno.EPIPE, True),
    ("linux", errno.ECONNRESET, True),
])
def test_desktop_log_pipe_only_retires_disconnected_writers(monkeypatch, platform, code, disconnected):
    writes = []

    class FailingFile(io.FileIO):
        def write(self, data):
            writes.append(bytes(data))
            raise OSError(code, os.strerror(code))

    class LogPipe(lifecycle._DesktopLogPipe, FailingFile):
        pass

    monkeypatch.setattr(lifecycle, "sys", SimpleNamespace(platform=platform))
    with LogPipe(os.devnull, "wb") as pipe:
        if disconnected:
            assert pipe.write(b"first") == 5
            assert pipe.write(b"next") == 4
            assert writes == [b"first"]
        else:
            for message in (b"first", b"next"):
                with pytest.raises(OSError) as error:
                    pipe.write(message)
                assert error.value.errno == code
            assert writes == [b"first", b"next"]


def test_closed_log_reader_cannot_abort_chat_greeting_or_session_list(server, monkeypatch):
    read_fd, write_fd = os.pipe()
    with os.fdopen(read_fd, "rb") as reader, os.fdopen(write_fd, "w", encoding="utf-8") as original:
        with monkeypatch.context() as patch:
            patch.setenv("VARIANT1_UI_PID", str(os.getpid()))
            patch.setattr(sys, "__stdout__", original)
            patch.setattr(sys, "stdout", original)
            lifecycle.protect_desktop_log_pipes()
            with sys.stdout as guarded:
                assert guarded is not original
                print("attached ✓", flush=True)
                assert reader.readline().strip().decode() == "attached ✓"
                reader.close()
                client = TestClient(server.app)
                with client.websocket_connect(f"/ws?token={server.AUTH_TOKEN}") as ws:
                    receive_until(ws, "hello")
                    ws.send_json({"type": "chat:sessions"})
                    receive_until(ws, "chat:sessions")
                assert not server.APP.hub.active


@pytest.mark.skipif(os.name != "posix", reason="Detached POSIX process groups")
def test_group_check_requires_a_matching_survivor_and_departed_leader():
    server = Path(__file__).resolve().parents[1] / "server.py"
    ui_pid = str(os.getpid())
    nonce = "fixture-instance"
    launch = """
import subprocess, sys
child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"],
                         stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL)
print(child.pid, flush=True)
sys.stdin.read()
"""
    with subprocess.Popen(
        [sys.executable, "-c", launch], start_new_session=True,
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
        env={**os.environ, "VARIANT1_UI_PID": ui_pid, "VARIANT1_BACKEND_INSTANCE_ID": nonce},
    ) as leader:
        member = psutil.Process(int(leader.stdout.readline()))
        args = [str(leader.pid), nonce, ui_pid]
        try:
            assert not lifecycle.owns_backend_group(args)
            leader.communicate(timeout=5)
            assert not lifecycle.owns_backend_group([args[0], "other", ui_pid])
            assert not lifecycle.owns_backend_group([args[0], nonce, str(os.getpid() + 1)])
            result = subprocess.run(
                [sys.executable, str(server), "--check-backend-group", *args],
                capture_output=True, timeout=10,
            )
            assert result.returncode == 0
            assert result.stdout == result.stderr == b""
        finally:
            if member.is_running():
                member.terminate()
            member.wait(timeout=5)
        assert not lifecycle.owns_backend_group(args)

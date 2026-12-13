"""Startup utilities used by server.py's composition root.

Port-file handshake and FastAPI lifespan start/stop for background workers.
"""

from __future__ import annotations

import asyncio
import inspect
import io
import json
import os
import stat
import sys
import tempfile
from contextlib import asynccontextmanager
from typing import Any, Awaitable, Callable

import psutil


class _DesktopLogPipe(io.FileIO):
    """The desktop log reader can disappear before backend teardown completes."""

    _disconnected = False

    def write(self, data):
        if not self._disconnected:
            try:
                return super().write(data)
            except (BrokenPipeError, ConnectionResetError):
                self._disconnected = True
        return memoryview(data).nbytes


def protect_desktop_log_pipes() -> None:
    """Keep a lost log reader from aborting requests or interpreter shutdown."""
    if not os.environ.get("VARIANT1_UI_PID"):
        return
    for name in ("stdout", "stderr"):
        stream = getattr(sys, name)
        if not isinstance(stream, io.TextIOWrapper) or stream is not getattr(sys, f"__{name}__"):
            continue
        fd = stream.fileno()
        mode = os.fstat(fd).st_mode
        if not (stat.S_ISFIFO(mode) or stat.S_ISSOCK(mode)):
            continue
        # Handle disconnection below the buffer, including on automatic flush.
        # The interpreter retains ownership of the original file descriptor.
        raw = _DesktopLogPipe(fd, "wb", closefd=False)
        buffer = io.BufferedWriter(raw) if isinstance(stream.buffer, io.BufferedIOBase) else raw
        setattr(sys, name, io.TextIOWrapper(
            buffer, encoding=stream.encoding, errors=stream.errors,
            line_buffering=stream.line_buffering, write_through=stream.write_through,
        ))


def engine_identity(arguments: list[str]) -> dict | None:
    if len(arguments) != 1:
        return None
    try:
        process = psutil.Process(int(arguments[0]))
        if process.pid <= 1:
            return None
        executable = process.exe()
        if os.path.basename(executable) not in {"llama-server", "whisper-server"} or not process.is_running():
            return None
        return {"path": executable, "started": process.create_time()}
    except (ValueError, OSError, psutil.Error):
        return None


def desktop_ui_pid(env) -> int | None:
    try:
        pid = int(env.get("VARIANT1_UI_PID", ""))
    except (TypeError, ValueError):
        return None
    return pid if 1 < pid <= 2**31 - 1 else None


def _ui_alive(pid: int, backend_started_at: float | None) -> bool | None:
    """The launching UI must predate this backend, even after PID reuse."""
    try:
        owner = psutil.Process(pid)
        if backend_started_at is not None and owner.create_time() > backend_started_at:
            return False
        return owner.status() not in (psutil.STATUS_ZOMBIE, psutil.STATUS_DEAD)
    except psutil.NoSuchProcess:
        return False
    except (psutil.Error, OSError):
        # A transient inspection failure is not evidence of an exit.
        return None


def backend_owner_info(arguments: list[str]) -> dict | None:
    """Report only the UI identity after verifying the saved backend identity."""
    if len(arguments) != 4:
        return None
    pid, started_at, instance_id, port_file = arguments
    try:
        process = psutil.Process(int(pid))
        if (process.pid <= 1 or not instance_id or not os.path.isabs(port_file)
                or process.create_time() != float(started_at)):
            return None
        if not os.path.samefile(process.exe(), psutil.Process().exe()):
            return None
        args = process.cmdline()[1:]
        if not getattr(sys, "frozen", False):
            server = os.path.join(os.path.dirname(__file__), "server.py")
            if not args or not os.path.isabs(args[0]) or not os.path.samefile(args[0], server):
                return None
            args = args[1:]
        if len(args) != 2 or args[0] != "--port-file" or not os.path.isabs(args[1]):
            return None
        actual_path = os.path.normcase(os.path.realpath(args[1]))
        if actual_path != os.path.normcase(os.path.realpath(port_file)):
            return None
        env = process.environ()
        if env.get("VARIANT1_BACKEND_INSTANCE_ID") != instance_id or not process.is_running():
            return None
        ui_pid = desktop_ui_pid(env)
        return {
            "ui_pid": ui_pid,
            "ui_alive": _ui_alive(ui_pid, process.create_time()) if ui_pid else None,
        }
    except (psutil.Error, OSError, ValueError, OverflowError):
        return None


def owns_backend_process(arguments: list[str]) -> bool:
    return backend_owner_info(arguments) is not None


def owns_backend_group(arguments: list[str]) -> bool:
    """Verify a surviving member of a detached POSIX backend's original session."""
    if os.name != "posix" or len(arguments) != 3:
        return False
    group, instance_id, ui_pid = arguments
    try:
        pgid = int(group)
        owner = int(ui_pid)
    except ValueError:
        return False
    if (not 1 < pgid <= 2**31 - 1 or not 1 < owner <= 2**31 - 1
            or not instance_id or pgid == os.getpgrp() or psutil.pid_exists(pgid)):
        return False
    for pid in psutil.pids():
        try:
            if os.getpgid(pid) != pgid or os.getsid(pid) != pgid:
                continue
            process = psutil.Process(pid)
            env = process.environ()
            if (env.get("VARIANT1_BACKEND_INSTANCE_ID") == instance_id
                    and desktop_ui_pid(env) == owner and process.is_running()
                    and os.getpgid(pid) == pgid and not psutil.pid_exists(pgid)):
                return True
        except (OSError, psutil.Error):
            continue
    return False


def write_port_file(path: str, payload: dict) -> None:
    """Atomically write the backend identity handshake Electron polls."""
    directory = os.path.dirname(os.path.abspath(path)) or "."
    os.makedirs(directory, exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=directory, prefix=".port-", suffix=".tmp")
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            json.dump(payload, f)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp, path)
    except Exception:
        if os.path.exists(tmp):
            os.remove(tmp)
        raise


def _remove_own_port_file(path: str, runtime: dict) -> None:
    """A later launch may already have published a replacement handshake."""
    try:
        with open(path, encoding="utf-8") as stream:
            record = json.load(stream)
        if (isinstance(record, dict) and record.get("pid") == os.getpid()
                and record.get("instance_id") == runtime.get("instance_id")):
            os.remove(path)
    except (OSError, ValueError):
        pass


async def _watch_desktop(server: Any, pid: int, started_at: float | None) -> None:
    """Request the same lifespan shutdown as Quit if Electron disappears."""
    while not server.should_exit:
        # Uvicorn skips its shutdown phase if should_exit is set during startup.
        if server.started and _ui_alive(pid, started_at) is False:
            server.should_exit = True
            return
        await asyncio.sleep(0.5)


def _process_started_at() -> float | None:
    try:
        return psutil.Process().create_time()
    except (psutil.Error, OSError):
        return None


def make_lifespan(
    *,
    runtime: dict,
    auth_token: Callable[[], str],
    version: str,
    start_workers: Callable[[], list | Awaitable[list]],
    shutdown: Callable[[], Awaitable[None]],
    activity_token: Callable[[], str] | None = None,
):
    """Build a FastAPI lifespan context for the composition root.

    ``runtime`` is the live ``_RUNTIME`` dict (host/port/port_file filled at main()).
    """

    @asynccontextmanager
    async def lifespan(app: Any):
        runtime["ready"] = False
        runtime["startup_error"] = ""
        port_file = runtime.get("port_file")
        ui_pid = runtime.get("ui_pid")
        started_at = _process_started_at()
        if ui_pid and _ui_alive(ui_pid, started_at) is False:
            raise RuntimeError("Desktop process exited before backend startup")
        if port_file:
            payload = {
                "port": runtime.get("port"),
                "token": auth_token(),
                "pid": os.getpid(),
                "version": version,
                "instance_id": runtime.get("instance_id"),
            }
            if activity_token is not None:
                payload["activity_token"] = activity_token()
            if started_at is not None:
                payload["process_started_at"] = started_at
            if ui_pid:
                payload["ui_pid"] = ui_pid
            write_port_file(port_file, payload)
            print(
                f"[variant1-backend] listening on {runtime.get('host')}:{runtime.get('port')}",
                flush=True,
            )
        tasks = []
        try:
            started = start_workers()
            if inspect.isawaitable(started):
                started = await started
            tasks = list(started or [])
            if ui_pid:
                tasks.append(asyncio.create_task(
                    _watch_desktop(runtime["server"], ui_pid, started_at),
                    name="desktop-owner",
                ))
            runtime["ready"] = True
            yield
        except Exception as exc:
            runtime["ready"] = False
            runtime["startup_error"] = str(exc)
            raise
        finally:
            runtime["ready"] = False
            for task in tasks:
                try:
                    task.cancel()
                except Exception:
                    pass
            if tasks:
                await asyncio.gather(*tasks, return_exceptions=True)
            try:
                await shutdown()
            finally:
                if port_file and (ui_pid or runtime["startup_error"]):
                    _remove_own_port_file(port_file, runtime)

    return lifespan

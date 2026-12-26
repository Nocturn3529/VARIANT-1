"""CI-only MCP transport for the driver installed by scripts/driver/install-cua-driver.js."""

from __future__ import annotations

import json
import os
import queue
from contextlib import contextmanager
from pathlib import Path
import subprocess
import sys
import threading
import time
from typing import Any, Mapping


class CuaDriverError(RuntimeError):
    """The cua-driver process failed or returned an MCP error."""


class CuaToolError(CuaDriverError):
    """The driver explicitly rejected this JSON-RPC request."""

    def __init__(self, message: str, *, refused: bool = False) -> None:
        super().__init__(message)
        self.refused = refused


def refusal_message(result: Mapping[str, Any]) -> str:
    error = result.get("error")
    error = error if isinstance(error, Mapping) else {}
    code = str(error.get("code") or result.get("code") or "input_refused")
    reason = error.get("hint") or result.get("detail") or result.get("hint") or result.get("summary") or result.get("suggestion")
    return f"{code}: {reason}"[:1000] if reason else code


_DRIVER_ENV_KEYS = frozenset({
    "PATH", "SYSTEMROOT", "SYSTEMDRIVE", "WINDIR", "COMSPEC", "PATHEXT",
    "TEMP", "TMP", "TMPDIR", "HOME", "USERPROFILE", "HOMEDRIVE", "HOMEPATH",
    "APPDATA", "LOCALAPPDATA", "PROGRAMDATA", "PROGRAMFILES", "PROGRAMFILES(X86)",
    "PROCESSOR_ARCHITECTURE", "NUMBER_OF_PROCESSORS",
    "USER", "USERNAME", "LOGNAME", "LANG", "LANGUAGE", "TZ",
    "DISPLAY", "WAYLAND_DISPLAY", "XAUTHORITY", "DBUS_SESSION_BUS_ADDRESS",
    "XDG_RUNTIME_DIR", "XDG_SESSION_TYPE", "XDG_CURRENT_DESKTOP",
    "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME",
    "CUA_DRIVER_RS_ENABLE_WAYLAND", "HYPRLAND_INSTANCE_SIGNATURE", "NIRI_SOCKET",
    "SWAYSOCK", "AT_SPI_BUS_ADDRESS",
})
_DRIVER_ENV_PREFIXES = ("LC_",)


def cua_driver_env(base: Mapping[str, str] | None = None) -> dict[str, str]:
    source = dict(os.environ if base is None else base)
    env = {
        key: value for key, value in source.items()
        if key.upper() in _DRIVER_ENV_KEYS
        or key.upper().startswith(_DRIVER_ENV_PREFIXES)
    }
    env["DO_NOT_TRACK"] = "1"
    env["CUA_DRIVER_RS_TELEMETRY_ENABLED"] = "0"
    return env


def driver_command() -> list[str]:
    root = Path(__file__).resolve().parents[2] / "bin" / "cua-driver"
    if sys.platform == "darwin":
        binary = root / "CuaDriver.app/Contents/MacOS/cua-driver"
    else:
        binary = root / ("cua-driver.exe" if sys.platform == "win32" else "cua-driver")
    stamp = root / "VERSION"
    if (not stamp.is_file() or stamp.resolve() != stamp or not binary.is_file()
            or binary.resolve() != binary or not os.access(binary, os.X_OK)
            or stamp.read_text(encoding="utf-8").strip() != DRIVER_VERSION):
        raise CuaDriverError("Run scripts/driver/install-cua-driver.js to install the pinned CI driver")
    # Bare MCP advertises only the four high-level tools. The Windows and
    # Linux checks use individual tools and own their runtime until EOF.
    # macOS passes the binary to MacDriverDaemon for its private socket.
    if sys.platform == "darwin":
        return [str(binary), "mcp"]
    return [str(binary), "mcp", "--embedded", "--direct"]


DRIVER_VERSION = Path(__file__).with_name("cua-driver.version").read_text(encoding="ascii").strip()


@contextmanager
def connect(command: list[str], required: tuple[str, ...]):
    client = CuaDriverClient(command)
    try:
        client.open()
        version = client.server_info.get("version")
        if version != DRIVER_VERSION:
            raise CuaDriverError(f"driver reports {version!r}, pinned {DRIVER_VERSION!r}")
        missing = set(required).difference(client.list_tools())
        if missing:
            raise CuaDriverError(f"missing driver tools {sorted(missing)}")
        yield client
    finally:
        client.close()


class CuaDriverClient:
    """MCP ``2025-06-18`` over newline-delimited JSON-RPC on stdio.

    Requests are serialized: one request owns the pipe until its response
    arrives, so concurrent callers can never consume each other's replies.
    """

    def __init__(
        self,
        command: list[str],
        *,
        env: Mapping[str, str] | None = None,
        timeout_s: float = 20.0,
    ) -> None:
        if not command or not command[0]:
            raise CuaDriverError("cua-driver command is empty")
        self.command = list(command)
        self.env = cua_driver_env() if env is None else dict(env)
        self.timeout_s = float(timeout_s)
        self.server_info: dict[str, Any] = {}
        self._process: subprocess.Popen[bytes] | None = None
        self._messages: queue.Queue[dict[str, Any] | None] = queue.Queue()
        self._reader: threading.Thread | None = None
        self._broken = threading.Event()
        self._request_lock = threading.RLock()
        self._stderr_lock = threading.Lock()
        self._stderr_text = ""
        self._id = 0
        self._closed = False

    def open(self) -> None:
        if self._process is not None:
            if self.alive():
                return
            self.close()
        self._closed = False
        self._messages = queue.Queue()
        self._broken = threading.Event()
        self._stderr_text = ""
        flags = getattr(subprocess, "CREATE_NO_WINDOW", 0) if sys.platform == "win32" else 0
        try:
            self._process = subprocess.Popen(
                self.command,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                env=self.env,
                creationflags=flags,
            )
        except OSError as exc:
            raise CuaDriverError(f"could not start cua-driver: {exc}") from exc
        self._reader = threading.Thread(
            target=self._read_loop, args=(self._process.stdout, self._messages, self._broken),
            name="cua-driver-mcp", daemon=True,
        )
        self._reader.start()
        threading.Thread(
            target=self._read_stderr, args=(self._process,), name="cua-driver-mcp-err", daemon=True,
        ).start()
        result = self._request("initialize", {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "variant1", "version": "0.1"},
        })
        info = result.get("serverInfo") if isinstance(result, dict) else None
        self.server_info = dict(info) if isinstance(info, dict) else {}
        self._notify("notifications/initialized", {})

    def alive(self) -> bool:
        process = self._process
        return not self._closed and not self._broken.is_set() and process is not None and process.poll() is None

    def close(self) -> None:
        self._closed = True
        process = self._process
        if process is None:
            return
        if process.stdin is not None:
            try:
                process.stdin.close()
            except OSError:
                pass
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=2)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=2)
        self._process = None

    def list_tools(self) -> list[str]:
        result = self._request("tools/list", {})
        tools = result.get("tools") if isinstance(result, dict) else None
        return [str(tool.get("name")) for tool in tools or () if isinstance(tool, dict)]

    def call_tool(self, name: str, arguments: Mapping[str, Any]) -> dict[str, Any]:
        result = self._request("tools/call", {
            "name": name,
            "arguments": dict(arguments),
        })
        if not isinstance(result, dict):
            raise CuaDriverError(f"cua-driver tool {name} returned {type(result).__name__}")
        payload = unwrap_tool_result(result)
        if result.get("isError"):
            if payload.get("effect") in ("refused", "none"):
                message = refusal_message(payload)
                detail = _error_text(result)
                if detail and detail not in message:
                    message = f"{message}. {detail}"
                raise CuaToolError(message, refused=True)
            raise CuaToolError(_error_text(result) or f"cua-driver tool {name} failed")
        return payload

    def _request(self, method: str, params: Mapping[str, Any]) -> Any:
        with self._request_lock:
            self._id += 1
            message_id = self._id
            self._write({
                "jsonrpc": "2.0",
                "id": message_id,
                "method": method,
                "params": dict(params),
            })
            deadline = time.monotonic() + self.timeout_s
            while True:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise CuaDriverError(f"cua-driver timed out{self._stderr_suffix()}")
                message = self._next(remaining)
                if message.get("id") != message_id:
                    continue
                if "error" in message:
                    error = message.get("error") or {}
                    detail = error.get("message") if isinstance(error, dict) else error
                    raise CuaToolError(f"cua-driver {method} failed: {detail}")
                return message.get("result")

    def _notify(self, method: str, params: Mapping[str, Any]) -> None:
        with self._request_lock:
            self._write({
                "jsonrpc": "2.0",
                "method": method,
                "params": dict(params),
            })

    def _write(self, payload: Mapping[str, Any]) -> None:
        process = self._process
        if process is None or process.stdin is None or self._closed or self._broken.is_set():
            raise CuaDriverError("cua-driver is not running")
        body = json.dumps(payload, separators=(",", ":")).encode("utf-8")
        try:
            process.stdin.write(body + b"\n")
            process.stdin.flush()
        except OSError as exc:
            self._broken.set()
            raise CuaDriverError(f"cua-driver stopped accepting requests{self._stderr_suffix()}") from exc

    def _stderr_suffix(self) -> str:
        with self._stderr_lock:
            detail = self._stderr_text.strip()
        return f": {detail}" if detail else ""

    def _next(self, timeout_s: float) -> dict[str, Any]:
        try:
            message = self._messages.get(timeout=timeout_s)
        except queue.Empty as exc:
            raise CuaDriverError(f"cua-driver timed out{self._stderr_suffix()}") from exc
        if message is None:
            raise CuaDriverError("cua-driver closed the connection")
        return message

    @staticmethod
    def _read_loop(stream, messages: queue.Queue, broken: threading.Event) -> None:
        try:
            for line in stream:
                if not line.strip():
                    continue
                payload = json.loads(line.decode("utf-8"))
                if not isinstance(payload, dict):
                    break
                messages.put(payload)
        except (OSError, ValueError, RecursionError):
            pass
        finally:
            broken.set()
            messages.put(None)
            stream.close()

    def _read_stderr(self, process: subprocess.Popen) -> None:
        stream = process.stderr
        if stream is None:
            return
        kept = bytearray()
        try:
            while True:
                chunk = stream.read(1024)
                if not chunk:
                    break
                kept.extend(chunk)
                if len(kept) > 4000:
                    del kept[:-4000]
                with self._stderr_lock:
                    if self._process is process:
                        self._stderr_text = kept.decode("utf-8", "replace")
        except Exception:
            return
        finally:
            stream.close()


def unwrap_tool_result(result: Mapping[str, Any]) -> dict[str, Any]:
    """Structured tool output, plus the first image the driver returned.

    Screenshots arrive as a separate MCP ``image`` content item, so they are
    attached as ``_image_base64`` / ``_image_mime_type``.
    """

    unwrapped: dict[str, Any] | None = None
    structured = result.get("structuredContent")
    if isinstance(structured, dict):
        unwrapped = dict(structured)
    else:
        for item in result.get("content") or ():
            if not isinstance(item, dict) or item.get("type") != "text":
                continue
            text = str(item.get("text") or "").strip()
            if not text:
                continue
            try:
                parsed = json.loads(text)
            except json.JSONDecodeError:
                continue
            if isinstance(parsed, dict):
                unwrapped = parsed
                break
    if unwrapped is None:
        unwrapped = {
            key: value for key, value in result.items() if key != "content"
        }
    for item in result.get("content") or ():
        if isinstance(item, dict) and item.get("type") == "image" and item.get("data"):
            unwrapped.setdefault("_image_base64", str(item.get("data")))
            unwrapped.setdefault("_image_mime_type", str(item.get("mimeType") or "image/png"))
            break
    return unwrapped


def _error_text(result: Mapping[str, Any]) -> str:
    for item in result.get("content") or ():
        if isinstance(item, dict) and item.get("text"):
            return str(item.get("text"))[:500]
    return ""

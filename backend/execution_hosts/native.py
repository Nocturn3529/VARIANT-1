from __future__ import annotations

import ctypes as c
from functools import cache
import json
import os
from pathlib import Path
import threading
import time

from process_tree import process_started_at

from .pipe_reader import PipeInput, PipeReader, join_readers, stop_readers


SELECTOR = "VARIANT1_RUST_EXECUTION_HOSTS"
_POLL, _COUNT, _CLOSE_INPUT, _RESIZE, _INTERRUPT, _TERMINATE, _RELEASE = range(1, 8)
_STREAMS = {"stdout": 1, "stderr": 2, "terminal": 3}
_Cancel = c.CFUNCTYPE(c.c_uint8)
_Collect = c.CFUNCTYPE(c.c_uint8, c.c_void_p, c.c_size_t, c.c_void_p, c.c_size_t, c.c_uint8)


class _Reply(c.Structure):
    _fields_ = [
        ("handle", c.c_uint64), ("value", c.c_int64),
        ("os_error", c.c_int32), ("message", c.c_char * 512),
    ]


def _bind(lib, name, args, result=c.c_int32):
    function = getattr(lib, "variant1_execution_" + name)
    function.restype = result
    function.argtypes = list(args)
    return function


class Library:
    def __init__(self, path):
        self.lib = c.CDLL(str(path))
        if _bind(self.lib, "abi", (), c.c_uint32)() != 1:
            raise RuntimeError(f"{SELECTOR} requires execution hosts ABI 1")
        self.pty_available = _bind(self.lib, "pty_available", (), c.c_uint8)
        reply = c.POINTER(_Reply)
        data = (c.c_void_p, c.c_size_t)
        self.spawn = _bind(self.lib, "spawn", (*data, reply))
        self.control = _bind(self.lib, "control", (c.c_uint64, c.c_uint8, c.c_uint16, c.c_uint16, reply))
        self.read = _bind(self.lib, "read", (c.c_uint64, c.c_uint8, *data, reply))
        self.write = _bind(self.lib, "write", (c.c_uint64, *data, reply))
        self.run = _bind(self.lib, "run", (*data, *data, _Cancel, _Collect, reply))


@cache
def selected_library() -> Library | None:
    setting = os.environ.get(SELECTOR)
    if setting is None:
        return None
    if not Path(setting).is_absolute():
        raise RuntimeError(f"{SELECTOR} requires an absolute library path")
    try:
        path = Path(setting).resolve(strict=True)
        if not path.is_file():
            raise OSError("expected a library file")
        return Library(path)
    except (AttributeError, OSError, ValueError) as exc:
        raise RuntimeError(f"Cannot load {SELECTOR}: {exc}") from exc


def _call(function, *args, pending=False, reply=None):
    result = _Reply() if reply is None else reply
    status = function(*args, c.byref(result))
    if status == 0:
        return result.value
    if status == 1 and pending:
        return None
    if status == 3:
        raise RuntimeError("Rust execution host panicked")
    message = result.message.decode("utf-8", "replace") or "Rust execution operation failed"
    if result.os_error:
        if os.name == "nt":
            raise OSError(0, message, None, result.os_error)
        raise OSError(result.os_error, message)
    raise OSError(message)


def _spec(argv, cwd, env, *, shell=False, transport="pipe", cols=0, rows=0):
    return {
        "argv": [os.fsdecode(item) for item in argv], "cwd": os.fsdecode(cwd),
        "env": {k: v for k, v in env.items() if not k.upper().startswith("VARIANT1_RUST_")},
        "shell": bool(shell), "transport": transport, "cols": cols, "rows": rows,
    }


def _encode(spec):
    return json.dumps(spec, ensure_ascii=False, separators=(",", ":")).encode("utf-8")


class _NativeStream:
    def __init__(self, library, handle, stream=None):
        self.library = library
        self.handle = handle
        self.stream = stream
        self.buffer = c.create_string_buffer(65536) if stream else None
        self.closed = False

    def read(self, size):
        count = _call(
            self.library.read, self.handle, self.stream, self.buffer,
            min(size, len(self.buffer)), pending=True,
        )
        return None if count is None else self.buffer[:count]

    def write(self, data):
        return _call(self.library.write, self.handle, bytes(data), len(data), pending=True)

    def close(self):
        if not self.closed and self.stream is None:
            _call(self.library.control, self.handle, _CLOSE_INPUT, 0, 0)
        self.closed = True


class NativeProcess:
    def __init__(
        self, library, argv, *, cwd, env, on_output, shell=False, terminal=False,
        cols=0, rows=0, force_pipe_fallback=False,
    ):
        self._lib = library
        self._lock = threading.RLock()
        self._closed = False
        self._code = None
        self._exited = threading.Event()
        self._readers = {}
        transport = "pipe"
        if terminal:
            pty = not force_pipe_fallback and bool(library.pty_available())
            transport = "pty" if pty else "pipe_fallback"
            self.capabilities = {
                "true_pty": pty, "ansi": pty, "cursor_motion": pty, "unicode": True,
                "resize": pty, "foreground_interrupt": pty or os.name != "nt",
                "backend_restart_survival": False, "ownership": "rust_backend",
            }
            if not pty:
                self.capabilities["degraded_reason"] = (
                    "pipe fallback explicitly requested" if force_pipe_fallback
                    else "ConPTY exports are unavailable on this Windows host"
                )
        self.transport = ("conpty" if os.name == "nt" else "posix_pty") if transport == "pty" else transport
        request = _encode(_spec(
            argv, cwd, env, shell=shell, transport=transport, cols=cols, rows=rows,
        ))
        reply = _Reply()
        try:
            self.pid = _call(library.spawn, request, len(request), reply=reply)
            self._handle = reply.handle
            self.pid_started_at = process_started_at(self.pid)
            self._input = PipeInput(_NativeStream(library, self._handle), nonblocking=True)
            for name in (("terminal",) if terminal else ("stdout", "stderr")):
                self._readers[name] = PipeReader(
                    _NativeStream(library, self._handle, _STREAMS[name]),
                    lambda data, name=name: on_output(name, data),
                    name=f"variant1-native-{name}-{self.pid}", nonblocking=True,
                )
        except BaseException:
            if reply.handle:
                try:
                    _call(library.control, reply.handle, _RELEASE, 1, 0)
                finally:
                    self.stop_output()
            raise

    def _control(self, operation, a=0, b=0):
        return _call(
            self._lib.control, self._handle, operation, a, b, pending=operation == _POLL,
        )

    def write(self, data, *, should_stop=None):
        return self._input.write(bytes(data), should_stop=should_stop)

    def close_input(self):
        self._input.close()

    def join_output(self, timeout=2.0):
        return join_readers(self._readers.values(), timeout)

    def stop_output(self, timeout=1.0):
        return stop_readers(self._readers.values(), timeout)

    def output_status(self):
        return {name: reader.status() for name, reader in self._readers.items()}

    def signal(self, name):
        normalized = str(name or "").strip().lower()
        if normalized in {"interrupt", "ctrl_c", "sigint"}:
            return bool(self._control(_INTERRUPT))
        if normalized in {"terminate", "kill"}:
            self.terminate()
            return True
        raise ValueError(f"unsupported signal: {name}")

    def resize(self, cols, rows):
        if not 2 <= cols <= 32767 or not 1 <= rows <= 32767:
            raise ValueError("invalid terminal dimensions")
        return bool(self._control(_RESIZE, cols, rows))

    def wait(self, timeout=None):
        deadline = None if timeout is None else time.monotonic() + max(0, timeout)
        while True:
            with self._lock:
                if self._code is None:
                    self._code = self._control(_POLL)
                if self._code is not None:
                    self._exited.set()
                    return self._code
            delay = 0.01 if deadline is None else min(0.01, deadline - time.monotonic())
            if delay <= 0:
                return None
            self._exited.wait(delay)

    def active_process_count(self):
        with self._lock:
            return 0 if self._closed else self._control(_COUNT)

    def terminate(self, *, force=True):
        with self._lock:
            if not self._closed:
                self._control(_TERMINATE, int(force))

    def close(self, *, terminate_tree=True):
        with self._lock:
            if self._closed:
                return
            if not terminate_tree and self.active_process_count():
                raise RuntimeError("cannot release a live owned process tree without termination")
            self._input.close(close_stream=False)
            self._code = self._control(_RELEASE, int(terminate_tree))
            self._closed = True
            self._exited.set()
        self.stop_output()


def run_bounded(
    library, argv, *, cwd, env, input_bytes, timeout, cancellation_requested,
    max_stdout_bytes, max_stderr_bytes, terminate_on_overflow,
):
    payload = bytes(input_bytes or b"")
    request = _encode({
        "spec": _spec(argv, cwd, env),
        "timeout_ms": int(max(0.1, float(timeout)) * 1000),
        "max_stdout_bytes": max(0, int(max_stdout_bytes)),
        "max_stderr_bytes": max(0, int(max_stderr_bytes)),
        "terminate_on_overflow": bool(terminate_on_overflow),
    })
    result = {}
    errors = []

    @_Cancel
    def cancelled():
        try:
            return int(bool(errors) or bool(cancellation_requested()))
        except BaseException as exc:
            errors.append(exc)
            return 1

    @_Collect
    def collect(stdout, stdout_len, stderr, stderr_len, flags):
        try:
            result.update(
                stdout=c.string_at(stdout, stdout_len), stderr=c.string_at(stderr, stderr_len),
                timed_out=bool(flags & 1), cancelled=bool(flags & 2),
                stdout_limit_exceeded=bool(flags & 4), stderr_limit_exceeded=bool(flags & 8),
            )
            return 1
        except BaseException as exc:
            errors.append(exc)
            return 0

    try:
        result["returncode"] = _call(
            library.run, request, len(request), payload, len(payload),
            cancelled if cancellation_requested is not None else _Cancel(), collect,
        )
    finally:
        if errors:
            raise errors[0]
    return result

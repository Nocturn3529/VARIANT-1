"""Persistent CPython serve loop for one VARIANT-1 durable-chat generation."""

from __future__ import annotations

import __future__
import ast
import asyncio
import base64
import codecs
import _thread
import inspect
import io
import json
import linecache
import os
import signal
import sys
import threading
import time
import traceback
import types
import weakref
from collections import deque
from contextlib import suppress
from itertools import count
from typing import Any, Mapping

from text_limits import truncated_text, utf8_prefix, utf8_suffix

from .capsule_contracts import CapsuleRestoreUnknownEffect
from .repl_protocol import (
    DEFAULT_MAX_REPL_FRAME_BYTES,
    JsonLineWriter,
    REPL_PROTOCOL_SCHEMA,
    ReplProtocolError,
    decode_line,
    event_frame,
    validate_request,
)
from .worker_context import WorkerContext


_ADMISSION_SCHEMA = "variant1.kernel-execution-admission.v1"
_EOF = object()
_FUTURE_FLAGS = sum(getattr(__future__, name).compiler_flag for name in __future__.all_feature_names)
_ORDERED_OUTPUT = {
    "stdout", "stderr", "result", "display", "update_display", "clear_output", "error",
}


def _positive_env_int(name: str, default: int) -> int:
    try:
        return max(1, int(os.environ.get(name, str(default))))
    except Exception:
        return max(1, int(default))


class _ProtocolEmitter:
    def __init__(self, stream: io.BufferedWriter) -> None:
        self.max_frame_bytes = _positive_env_int(
            "VARIANT1_REPL_MAX_FRAME_BYTES", DEFAULT_MAX_REPL_FRAME_BYTES
        )
        self.writer = JsonLineWriter(
            stream, max_bytes=self.max_frame_bytes
        )
        self.output_positions = count(1)
        self._background_lock = threading.Lock()
        self._active: str | None = None
        self._budget = _positive_env_int("VARIANT1_KERNEL_STREAM_CELL_BYTES", 16 * 1024 * 1024)
        self._remaining = self._budget
        self._frames = 256

    def active(self, request_id: str | None) -> None:
        with self._background_lock:
            self._active = request_id
            if request_id:
                self._remaining = self._budget
                self._frames = 256

    def _admit_output(self, request_id: str | None, fields: dict[str, Any]) -> bool:
        # A shared allowance for raw file descriptors, threads without an
        # admission and tasks from *all* older cells. No lifecycle events here.
        with self._background_lock:
            if request_id and request_id == self._active:
                return True
            if not self._frames or not self._remaining:
                return False
            if "text" in fields:
                raw = fields["text"].encode("utf-8")
                if len(raw) > self._remaining:
                    fields["text"] = utf8_prefix(raw, self._remaining).decode("utf-8")
                size = min(len(raw), self._remaining)
            else:
                if not request_id:
                    return False
                size = len(json.dumps(fields, ensure_ascii=False).encode("utf-8"))
                if size > self._remaining:
                    return False
            self._remaining -= size
            self._frames -= 1
            return True

    def emit(
        self, frame_type: str, request_id: str | None = None, **fields: Any
    ) -> None:
        if frame_type in _ORDERED_OUTPUT:
            if not self._admit_output(request_id, fields):
                return
            if "output_position" not in fields:
                fields["output_position"] = next(self.output_positions)
        self.writer.write(event_frame(request_id, frame_type, **fields))


class _EventTextStream(io.TextIOBase):
    """Python-level stream whose ContextVar attribution follows asyncio tasks."""

    def __init__(
        self,
        context: WorkerContext,
        emitter: _ProtocolEmitter,
        kind: str,
        *,
        chunk_bytes: int,
        budget: "_CellStreamBudget",
    ) -> None:
        super().__init__()
        self.context = context
        self.emitter = emitter
        self.kind = str(kind)
        self.chunk_bytes = max(1, int(chunk_bytes))
        self.budget = budget
        self._pending = b""
        self._pending_id: str | None = None
        self._emitted_for_id = False
        self._lock = threading.RLock()

    @property
    def encoding(self) -> str:
        return "utf-8"

    @property
    def errors(self) -> str:
        return "replace"

    @property
    def buffer(self) -> "_EventBinaryStream":
        return _EventBinaryStream(self)

    def writable(self) -> bool:
        return True

    def isatty(self) -> bool:
        return False

    def fileno(self) -> int:
        return 2 if self.kind == "stderr" else 1

    def flush(self) -> None:
        with self._lock:
            self._flush_pending(force=True)

    def _emit_raw(self, raw: bytes) -> None:
        if not raw:
            return
        self.emitter.emit(
            self.kind,
            self._pending_id,
            text=raw.decode("utf-8", errors="replace"),
        )
        self._emitted_for_id = True

    def _flush_pending(self, *, force: bool = False) -> None:
        pending, offset = self._pending, 0
        try:
            while offset < len(pending):
                remaining = len(pending) - offset
                if remaining >= self.chunk_bytes:
                    size = self._utf8_prefix_size(
                        pending[offset:offset + self.chunk_bytes + 4], self.chunk_bytes,
                    )
                elif force:
                    size = remaining
                elif not self._emitted_for_id and b"\n" in pending[offset:]:
                    size = pending.index(b"\n", offset) - offset + 1
                elif pending.count(b"\n", offset) >= 16:
                    size = pending.rindex(b"\n", offset) - offset + 1
                else:
                    break
                raw = pending[offset:offset + size]
                offset += size
                self._emit_raw(raw)
        finally:
            self._pending = pending[offset:]

    @staticmethod
    def _utf8_prefix_size(raw: bytes, limit: int) -> int:
        """Choose a bounded prefix ending on a complete UTF-8 code point."""

        cap = max(1, min(len(raw), int(limit)))
        candidate = raw[:cap]
        try:
            candidate.decode("utf-8", errors="strict")
            return cap
        except UnicodeDecodeError as exc:
            if exc.reason == "unexpected end of data" and exc.end == len(candidate):
                if exc.start > 0:
                    return exc.start
                for size in range(cap + 1, min(len(raw), cap + 4) + 1):
                    try:
                        raw[:size].decode("utf-8", errors="strict")
                        return size
                    except UnicodeDecodeError:
                        continue
            return cap

    def write(self, value: Any) -> int:
        text = str(value)
        if not text:
            return 0
        raw = text.encode("utf-8", errors="replace")
        self._write_bytes(raw, complete=True)
        return len(text)

    def _write_bytes(self, raw: bytes, *, complete: bool = False) -> None:
        request_id = self.context.current_request_id()
        with self.budget.write_lock:
            key = (self, request_id)
            if complete and key not in self.budget.incomplete:
                self._write_complete(request_id, raw)
                return
            raw = self.budget.incomplete.pop(key, b"") + raw
            text, consumed = codecs.utf_8_decode(raw, "replace", False)
            if consumed < len(raw):
                # At most three bytes per stream and request. Older tasks
                # cannot evict either foreground stream.
                if not self.budget.background(request_id) or len(self.budget.incomplete) < 16:
                    self.budget.incomplete[key] = raw[consumed:]
                else:
                    text += "\ufffd"
            if text:
                self._write_complete(request_id, text.encode("utf-8"))

    def _write_complete(self, request_id: str | None, raw: bytes) -> None:
        with self.budget.write_lock:
            self.budget.switch_to(self)
            head, tail = self.budget.split(request_id, raw)
            with self._lock:
                if self._pending and request_id != self._pending_id:
                    self._flush_pending(force=True)
                if request_id != self._pending_id:
                    self._pending_id = request_id
                    self._emitted_for_id = False
                self._pending += head
                self._flush_pending(
                    force=bool(tail) or b"\n" in head and self.budget.background(request_id)
                )
            if tail:
                self.budget.retain_tail(self, tail)


class _EventBinaryStream(io.RawIOBase):
    def __init__(self, owner: _EventTextStream) -> None:
        self.owner = owner

    def writable(self) -> bool:
        return True

    def write(self, value: Any) -> int:
        raw = bytes(value)
        self.owner._write_bytes(raw)
        return len(raw)

    def flush(self) -> None:
        self.owner.flush()


class _CellStreamBudget:
    def __init__(self, max_bytes: int, *, background=lambda _request: False) -> None:
        self.max_bytes = max(1, int(max_bytes))
        self.tail_cap = self.max_bytes // 4
        self.request_id: str | None = None
        self.head_room = self.max_bytes - self.tail_cap
        self.tail_seen = 0
        self.tail_size = 0
        self.tail = deque()
        self.incomplete: dict[tuple[_EventTextStream, str | None], bytes] = {}
        self.write_lock = threading.RLock()
        self.background = background
        self.current_stream: _EventTextStream | None = None

    def switch_to(self, stream: _EventTextStream) -> None:
        if self.current_stream is not stream:
            self.flush()
            self.current_stream = stream

    def flush(self) -> None:
        with self.write_lock:
            if self.current_stream is not None:
                self.current_stream.flush()

    def split(self, request_id: str | None, raw: bytes) -> tuple[bytes, bytes]:
        if not request_id or self.background(request_id):
            return raw, b""
        if request_id != self.request_id:
            if self.request_id is not None:
                self.finish(self.request_id)
            self.request_id = request_id
        head = utf8_prefix(raw, self.head_room)
        self.head_room = self.head_room - len(head) if len(head) == len(raw) else 0
        return head, raw[len(head):]

    def retain_tail(self, stream: _EventTextStream, raw: bytes) -> None:
        self.tail_seen += len(raw)
        raw = utf8_suffix(raw, self.tail_cap)
        if not raw:
            return
        position = next(stream.emitter.output_positions)
        if self.tail:
            last_stream, last_position, last_raw = self.tail[-1]
            if last_stream is stream and position == last_position + 1 and len(last_raw) + len(raw) <= stream.chunk_bytes:
                self.tail.pop()
                self.tail_size -= len(last_raw)
                raw = last_raw + raw
        self.tail.append((stream, position, raw))
        self.tail_size += len(raw)
        while self.tail_size > self.tail_cap or len(self.tail) > 256:
            first_stream, first_position, first_raw = self.tail.popleft()
            self.tail_size -= len(first_raw)
            if len(self.tail) < 256:
                retained = utf8_suffix(first_raw, self.tail_cap - self.tail_size)
                if retained:
                    self.tail.appendleft((first_stream, first_position, retained))
                    self.tail_size += len(retained)

    def finish(self, request_id: str | None) -> None:
        with self.write_lock:
            for (stream, origin), raw in list(self.incomplete.items()):
                del self.incomplete[stream, origin]
                stream._write_complete(origin, raw.decode("utf-8", "replace").encode("utf-8"))
            self.flush()
            if not request_id or request_id != self.request_id:
                return
            omitted = self.tail_seen - self.tail_size
            pending = self.tail
            if omitted and not pending and self.current_stream is not None:
                stream = self.current_stream
                pending.append((stream, next(stream.emitter.output_positions), b""))
            while pending:
                stream, position, raw = pending.popleft()
                offset = 0
                while offset == 0 or offset < len(raw):
                    size = stream._utf8_prefix_size(
                        raw[offset:offset + stream.chunk_bytes + 4], stream.chunk_bytes,
                    )
                    stream.emitter.emit(
                        stream.kind, request_id,
                        text=raw[offset:offset + size].decode("utf-8"),
                        output_position=position, deferred=True,
                        worker_dropped_bytes=omitted,
                    )
                    offset += size
                    omitted = 0
            self.request_id = None
            self.head_room = self.max_bytes - self.tail_cap
            self.tail_seen = self.tail_size = 0


def _drain_raw_fd(
    fd: int,
    emitter: _ProtocolEmitter,
    kind: str,
    chunk_bytes: int,
) -> None:
    decoder = codecs.getincrementaldecoder("utf-8")(errors="replace")
    try:
        while True:
            raw = os.read(fd, max(256, int(chunk_bytes)))
            if not raw:
                break
            text = decoder.decode(raw)
            if text:
                emitter.emit(kind, None, text=text, unattributed=True)
        tail = decoder.decode(b"", final=True)
        if tail:
            emitter.emit(kind, None, text=tail, unattributed=True)
    except Exception as exc:
        with suppress(Exception):
            emitter.emit(
                "diagnostic",
                None,
                code="raw_stream_drain_failed",
                message=type(exc).__name__,
            )
    finally:
        with suppress(OSError):
            os.close(fd)


def _prepare_private_protocol_streams() -> tuple[
    io.BufferedReader, io.BufferedWriter, int, int
]:
    """Keep protocol handles private and isolate native standard streams."""

    control_fd = os.dup(0)
    protocol_fd = os.dup(1)
    null_stdin = os.open(os.devnull, os.O_RDONLY)
    try:
        os.dup2(null_stdin, 0)
    finally:
        os.close(null_stdin)
    stdout_read, stdout_write = os.pipe()
    stderr_read, stderr_write = os.pipe()
    os.dup2(stdout_write, 1)
    os.dup2(stderr_write, 2)
    os.close(stdout_write)
    os.close(stderr_write)
    control = os.fdopen(control_fd, "rb", buffering=0)
    protocol = os.fdopen(protocol_fd, "wb", buffering=0)
    sys.stdin = open(os.devnull, "r", encoding="utf-8")
    return control, protocol, stdout_read, stderr_read


def _strict_copy(value: Any) -> Any:
    return json.loads(
        json.dumps(
            value,
            allow_nan=False,
            ensure_ascii=False,
            separators=(",", ":"),
            sort_keys=True,
        )
    )


def _bounded_rich_bundle(
    data: Any,
    metadata: Any,
    *,
    max_bytes: int,
) -> tuple[dict[str, Any], dict[str, Any]]:
    if not isinstance(data, Mapping):
        return {}, {}
    admitted: dict[str, Any] = {}
    used = 0
    omitted: list[dict[str, Any]] = []
    for index, (raw_type, value) in enumerate(data.items()):
        if index >= 32:
            omitted.append({"media_type": "*", "reason": "alternative_limit"})
            break
        media_type = str(raw_type or "")[:128]
        if not media_type:
            continue
        if isinstance(value, bytes):
            value = base64.b64encode(value).decode("ascii")
        try:
            clean = _strict_copy(value)
            size = len(
                json.dumps(
                    clean,
                    allow_nan=False,
                    ensure_ascii=False,
                    separators=(",", ":"),
                ).encode("utf-8")
            )
        except Exception:
            omitted.append({"media_type": media_type, "reason": "not_json"})
            continue
        if size > max_bytes or used + size > max_bytes:
            omitted.append({
                "media_type": media_type,
                "bytes_at_least": size,
                "reason": "worker_rich_message_limit",
            })
            continue
        admitted[media_type] = clean
        used += size
    try:
        clean_metadata = _strict_copy(metadata) if isinstance(metadata, Mapping) else {}
    except Exception:
        clean_metadata = {}
    if omitted:
        marker = "[rich output omitted before REPL transport: " + ", ".join(
            str(item.get("media_type") or "output") for item in omitted
        ) + "]"
        fallback = str(admitted.get("text/plain") or "")
        admitted["text/plain"] = (fallback + "\n" + marker).strip()
        variant1 = (
            dict(clean_metadata.get("variant1"))
            if isinstance(clean_metadata.get("variant1"), dict)
            else {}
        )
        variant1["worker_omitted_mime"] = omitted
        clean_metadata["variant1"] = variant1
    return admitted, clean_metadata


def _mime_bundle(value: Any, *, max_bytes: int) -> tuple[dict[str, Any], dict[str, Any]]:
    data: dict[str, Any] = {}
    metadata: dict[str, Any] = {}

    def warn(hook: str, exc: Exception) -> None:
        detail, _ = truncated_text(_safe_exception_text(exc), 256)
        with suppress(Exception):
            print(f"Display warning: {hook} failed ({type(exc).__name__}: {detail})", file=sys.stderr)

    try:
        mime_method = getattr(value, "_repr_mimebundle_", None)
        if callable(mime_method):
            rendered = mime_method()
            if isinstance(rendered, tuple) and len(rendered) == 2:
                raw_data, raw_metadata = rendered
            else:
                raw_data, raw_metadata = rendered, {}
            if isinstance(raw_data, Mapping):
                data.update(raw_data)
            if isinstance(raw_metadata, Mapping):
                metadata.update(raw_metadata)
    except Exception as exc:
        warn("_repr_mimebundle_", exc)
    method_types = (
        ("text/html", "_repr_html_"),
        ("text/markdown", "_repr_markdown_"),
        ("image/svg+xml", "_repr_svg_"),
        ("image/png", "_repr_png_"),
        ("image/jpeg", "_repr_jpeg_"),
        ("application/json", "_repr_json_"),
    )
    for media_type, method_name in method_types:
        if media_type in data:
            continue
        try:
            method = getattr(value, method_name, None)
            if callable(method):
                rendered = method()
                if rendered is not None:
                    data[media_type] = rendered
        except Exception as exc:
            warn(method_name, exc)
    if "text/plain" not in data:
        try:
            data["text/plain"] = repr(value)
        except Exception as exc:
            warn("repr", exc)
            data["text/plain"] = f"<{type(value).__name__} repr failed: {type(exc).__name__}>"
    try:
        return _bounded_rich_bundle(data, metadata, max_bytes=max_bytes)
    except Exception as exc:
        warn("MIME bundle", exc)
        return _bounded_rich_bundle(
            {"text/plain": data["text/plain"]}, {}, max_bytes=max_bytes
        )


def _safe_exception_text(exc: BaseException) -> str:
    """Keep exception reporting independent of model-defined formatting."""
    try:
        value = str(exc)
    except BaseException:
        value = "<exception str() failed>"
    return value.encode("utf-8", errors="backslashreplace").decode("utf-8")


def _clean_traceback(exc: BaseException, filename: str) -> list[str]:
    worker_file = os.path.normcase(os.path.abspath(__file__))

    def frames_for(error: BaseException) -> list[traceback.FrameSummary]:
        frames = [
            frame for frame in traceback.extract_tb(error.__traceback__, limit=-24)
            if os.path.normcase(os.path.abspath(frame.filename)) != worker_file
        ]
        if type(error).__name__ == "Variant1CapabilityError" and getattr(error, "code", None) in (
            "browser_input_rejected", "browser_unknown_effect",
        ):
            return [traceback.FrameSummary(f.filename, f.lineno, f.name, line="") for f in frames]
        return frames

    def bounded(text: str, cap: int = 1024) -> str:
        return truncated_text(text.rstrip("\n"), cap, marker="…")[0]

    frames = frames_for(exc)
    lines = ["Traceback (most recent call last):\n"] if frames else []
    lines.extend(traceback.format_list(frames[-10:]))
    if not isinstance(exc, BaseExceptionGroup) and exc.__cause__ is None and (
        exc.__context__ is None or exc.__suppress_context__
    ):
        lines.extend(traceback.format_exception_only(type(exc), exc))
    else:
        lines.append(f"{type(exc).__name__}: {_safe_exception_text(exc)}")
    lines = [bounded(line) for line in lines[-12:]]

    seen = {id(exc)}
    omitted = False

    def related(error: BaseException, depth: int) -> None:
        nonlocal omitted
        links = []
        if error.__cause__ is not None:
            links.append(("Caused by", error.__cause__))
        elif error.__context__ is not None and not error.__suppress_context__:
            links.append(("While handling", error.__context__))
        if isinstance(error, BaseExceptionGroup):
            if len(error.exceptions) > 10:
                omitted = True
            links.extend(
                (f"Exception {index}", child)
                for index, child in enumerate(error.exceptions[:10], 1)
            )
        for label, child in links:
            if depth > 5 or len(seen) >= 11:
                omitted = True
                break
            if id(child) in seen:
                continue
            seen.add(id(child))
            stack = frames_for(child)
            frame = next(
                (item for item in reversed(stack)
                 if item.filename == filename or item.filename.startswith("<variant1-cell:")),
                stack[-1] if stack else None,
            )
            detail = bounded(f"{type(child).__name__}: {_safe_exception_text(child)}", 480)
            source = traceback.format_list([frame])[0] if frame else ""
            lines.append(bounded(f"{'  ' * depth}{label}: {detail}\n{source}"))
            related(child, depth + 1)

    related(exc, 1)
    if omitted:
        lines.append("[Additional exceptions omitted]")
    return lines


def _compile_cell(source: str, filename: str, future_flags: int = 0) -> tuple[Any, bool]:
    flags = ast.PyCF_ALLOW_TOP_LEVEL_AWAIT | future_flags
    tree = compile(source, filename, "exec", flags=flags | ast.PyCF_ONLY_AST, dont_inherit=True)
    has_result = bool(tree.body and isinstance(tree.body[-1], ast.Expr))
    if has_result:
        expression = tree.body[-1]
        assignment = ast.Assign(
            targets=[ast.Name(id="_variant1_cell_result", ctx=ast.Store())],
            value=expression.value,
        )
        ast.copy_location(assignment, expression)
        tree.body[-1] = assignment
        ast.fix_missing_locations(tree)
    compiled = compile(
        tree,
        filename,
        "exec",
        flags=flags,
        dont_inherit=True,
    )
    return compiled, has_result


def _retain_cell_source(code: types.CodeType, source: str) -> None:
    """Keep the cell's source available while its code or any nested code lives."""
    filename = code.co_filename
    entry = (len(source), None, source.splitlines(keepends=True), filename)
    linecache.cache[filename] = entry
    # Tracebacks use co_filename, but frozen inspect resolves it under the bundle.
    lookup_names = {filename}
    inspect_name = inspect.getsourcefile(code)
    if inspect_name and inspect_name != filename:
        linecache.cache[inspect_name] = entry
        lookup_names.add(inspect_name)
    remaining = 0

    def released():
        nonlocal remaining
        remaining -= 1
        if remaining == 0:
            for name in lookup_names:
                if linecache.cache.get(name) is entry:
                    del linecache.cache[name]

    pending = [code]
    while pending:
        current = pending.pop()
        remaining += 1
        weakref.finalize(current, released)
        pending.extend(item for item in current.co_consts if isinstance(item, types.CodeType))


class _DisplayHandle:
    """Small update handle returned by the worker's native ``display``."""

    def __init__(self, display_id: str, display_function: Any) -> None:
        self.display_id = str(display_id)
        self._display = display_function

    def update(
        self,
        value: Any = None,
        *,
        raw: bool = False,
        metadata: Mapping[str, Any] | None = None,
    ) -> None:
        self._display(
            value,
            raw=raw,
            metadata=metadata,
            display_id=self.display_id,
            update=True,
        )


class ReplWorker:
    def __init__(
        self,
        *,
        control: io.BufferedReader,
        protocol: io.BufferedWriter,
        raw_stdout_fd: int,
        raw_stderr_fd: int,
    ) -> None:
        self.control = control
        self.emitter = _ProtocolEmitter(protocol)
        self.raw_stdout_fd = raw_stdout_fd
        self.raw_stderr_fd = raw_stderr_fd
        self.generation = int(os.environ["VARIANT1_KERNEL_GENERATION"])
        self.nonce = str(os.environ["VARIANT1_KERNEL_NONCE"])
        self.stream_chunk_bytes = _positive_env_int(
            "VARIANT1_KERNEL_STREAM_CHUNK_BYTES", 64 * 1024
        )
        self.rich_message_bytes = _positive_env_int(
            "VARIANT1_KERNEL_RICH_MESSAGE_BYTES", 8 * 1024 * 1024
        )
        self.stream_cell_bytes = _positive_env_int(
            "VARIANT1_KERNEL_STREAM_CELL_BYTES", 16 * 1024 * 1024
        )
        self.queue: asyncio.Queue[Any] = asyncio.Queue()
        self.loop: asyncio.AbstractEventLoop | None = None
        self.reader_thread: threading.Thread | None = None
        self.raw_threads: list[threading.Thread] = []
        self.control_read_allowed = threading.Event()
        self.control_read_allowed.set()
        self.active_task: asyncio.Task | None = None
        self.active_id = ""
        self.in_flight: set[str] = set()
        self._interrupt_lock = threading.Lock()
        self._queued_execution_ids: set[str] = set()
        self._pending_interrupts: set[str] = set()
        self._signal_target = ""
        self._active_phase = "idle"
        self.execution_count = 0
        self.future_flags = 0
        self.stopping = False
        self.diagnostics = str(
            os.environ.get("VARIANT1_REPL_DIAGNOSTICS") or ""
        ).strip() == "1"
        self.last_phase = "idle"
        self.context = WorkerContext(
            generation=self.generation,
            runtime_profile={},
            emit=self.emitter.emit,
        )

    def _diagnostic(self, phase: str) -> None:
        self.last_phase = str(phase)
        if self.diagnostics:
            self.emitter.emit(
                "diagnostic",
                self.context.current_request_id(),
                code="repl_phase",
                message=str(phase),
            )

    @staticmethod
    def _cell_frame(frame: Any) -> bool:
        """Return whether a signal interrupted model-authored cell code."""

        current = frame
        for _ in range(256):
            if current is None:
                return False
            filename = str(getattr(current.f_code, "co_filename", "") or "")
            if current.f_code is JsonLineWriter.write.__code__:
                # Leave any partially written frame intact. Task cancellation
                # takes effect at the next yield or settlement.
                return False
            if filename.startswith("<variant1-cell:"):
                return True
            current = current.f_back
        return False

    def _sigint_handler(self, _signum: int, frame: Any) -> None:
        """Route one reader-targeted SIGINT only to its exact active cell."""

        task = self.active_task
        target = self._signal_target
        if (
            not target
            or target != self.active_id
            or self._active_phase != "executing"
            or task is None
            or task.done()
        ):
            return
        try:
            running = asyncio.current_task(self.loop)
        except (RuntimeError, TypeError):
            running = None
        if running is task and self._cell_frame(frame):
            raise KeyboardInterrupt
        task.cancel()

    def _deliver_main_thread_interrupt(
        self, target_id: str, task: asyncio.Task[Any]
    ) -> None:
        """Best-effort CPython interrupt without creating another executor."""

        if target_id != self._signal_target or task is not self.active_task:
            return
        try:
            if os.name != "nt" and hasattr(signal, "pthread_kill"):
                signal.pthread_kill(threading.main_thread().ident, signal.SIGINT)
            else:
                _thread.interrupt_main()
            if self.loop is not None:
                self.loop.call_soon_threadsafe(lambda: None)
        except BaseException:
            if self.loop is not None:
                self.loop.call_soon_threadsafe(task.cancel)

    def _reader_interrupt(self, request: Mapping[str, Any]) -> None:
        """Handle targeted interrupts on the existing blocking reader thread."""

        request_id = str(request.get("id") or "")
        target_id = str(request.get("target_id") or "")
        task: asyncio.Task[Any] | None = None
        pending = False
        matched = False
        with self._interrupt_lock:
            if (
                target_id
                and target_id == self.active_id
                and self.active_task is not None
                and not self.active_task.done()
                and self._active_phase == "executing"
            ):
                matched = True
                self._signal_target = target_id
                task = self.active_task
            elif target_id and target_id in self._queued_execution_ids:
                self._pending_interrupts.add(target_id)
                pending = True
                matched = True
        self._done(
            request_id,
            status="ok",
            result={
                "matched": matched,
                "pending": pending,
                "target_id": target_id,
            },
        )
        if task is not None:
            self._deliver_main_thread_interrupt(target_id, task)

    def _read_requests(self) -> None:
        assert self.loop is not None
        pending = bytearray()
        head = searched = 0
        oversized = False
        try:
            while True:
                self.control_read_allowed.wait()
                try:
                    chunk = os.read(self.control.fileno(), 64 * 1024)
                except Exception as exc:
                    self.loop.call_soon_threadsafe(
                        self.queue.put_nowait,
                        {"_protocol_error": str(exc) or type(exc).__name__},
                    )
                    return
                if not chunk:
                    if len(pending) > head:
                        self.loop.call_soon_threadsafe(
                            self.queue.put_nowait,
                            {"_protocol_error": "REPL frame ended before newline"},
                        )
                    self.loop.call_soon_threadsafe(self.queue.put_nowait, _EOF)
                    return
                pending.extend(chunk)
                while True:
                    newline = pending.find(b"\n", searched)
                    if newline < 0:
                        searched = len(pending)
                        if oversized or len(pending) - head > self.emitter.max_frame_bytes:
                            pending.clear()
                            head = searched = 0
                            if not oversized:
                                oversized = True
                                self.loop.call_soon_threadsafe(
                                    self.queue.put_nowait,
                                    {"_protocol_error": "REPL frame is oversized"},
                                )
                        break
                    raw = bytes(pending[head:newline + 1])
                    head = searched = newline + 1
                    if oversized:
                        oversized = False
                        continue
                    try:
                        frame = decode_line(
                            raw, max_bytes=self.emitter.max_frame_bytes
                        )
                    except Exception as exc:
                        self.loop.call_soon_threadsafe(
                            self.queue.put_nowait,
                            {"_protocol_error": str(exc) or type(exc).__name__},
                        )
                        continue
                    frame_type = str(frame.get("type") or "")
                    if frame_type == "interrupt":
                        try:
                            self._reader_interrupt(validate_request(frame))
                        except Exception as exc:
                            self.loop.call_soon_threadsafe(
                                self.queue.put_nowait,
                                {"_protocol_error": str(exc) or type(exc).__name__},
                            )
                        continue
                    if frame_type == "execute":
                        try:
                            validated = validate_request(frame)
                        except Exception:
                            validated = None
                        if validated is not None:
                            with self._interrupt_lock:
                                self._queued_execution_ids.add(
                                    str(validated["id"])
                                )
                    self.loop.call_soon_threadsafe(self.queue.put_nowait, frame)
                if head and head >= len(pending) // 2:
                    del pending[:head]
                    searched -= head
                    head = 0
        except BaseException as exc:
            with suppress(RuntimeError):
                self.loop.call_soon_threadsafe(
                    self.queue.put_nowait,
                    {"_protocol_error": type(exc).__name__},
                )

    def _start_threads(self) -> None:
        self.reader_thread = threading.Thread(
            target=self._read_requests,
            name="variant1-repl-control",
            daemon=True,
        )
        self.reader_thread.start()
        for fd, kind in (
            (self.raw_stdout_fd, "stdout"),
            (self.raw_stderr_fd, "stderr"),
        ):
            thread = threading.Thread(
                target=_drain_raw_fd,
                args=(fd, self.emitter, kind, self.stream_chunk_bytes),
                name=f"variant1-repl-raw-{kind}",
                daemon=True,
            )
            thread.start()
            self.raw_threads.append(thread)

    def _install_runtime(self) -> None:
        from .worker_bridge import install_worker_namespace

        install_worker_namespace(self.context)
        stream_budget = self.stream_budget = _CellStreamBudget(
            self.stream_cell_bytes, background=lambda request: not request or request != self.active_id
        )
        stdout = _EventTextStream(
            self.context,
            self.emitter,
            "stdout",
            chunk_bytes=self.stream_chunk_bytes,
            budget=stream_budget,
        )
        stderr = _EventTextStream(
            self.context,
            self.emitter,
            "stderr",
            chunk_bytes=self.stream_chunk_bytes,
            budget=stream_budget,
        )
        sys.stdout = stdout
        sys.stderr = stderr
        sys.__stdout__ = stdout
        sys.__stderr__ = stderr

        def display(
            value: Any = None,
            *,
            raw: bool = False,
            metadata: Mapping[str, Any] | None = None,
            display_id: str | None = None,
            update: bool = False,
        ) -> Any:
            if raw and isinstance(value, Mapping):
                bundle, clean_metadata = _bounded_rich_bundle(
                    value,
                    metadata or {},
                    max_bytes=self.rich_message_bytes,
                )
            else:
                bundle, clean_metadata = _mime_bundle(
                    value, max_bytes=self.rich_message_bytes
                )
                if metadata:
                    clean_metadata.update(_strict_copy(dict(metadata)))
            stream_budget.flush()
            self.emitter.emit(
                "update_display" if update else "display",
                self.context.current_request_id(),
                data=bundle,
                metadata=clean_metadata,
                display_id=str(display_id or ""),
            )
            if display_id and not update:
                return _DisplayHandle(str(display_id), display)
            return None

        def clear_output(*, wait: bool = False) -> None:
            stream_budget.flush()
            self.emitter.emit(
                "clear_output",
                self.context.current_request_id(),
                wait=bool(wait),
            )

        helpers = {"display": display, "clear_output": clear_output}
        self.context.runtime_globals.update(helpers)
        self.context.protected_globals.update(helpers)
        self.context.namespace.update(helpers)
        signal.signal(signal.SIGINT, self._sigint_handler)
        if self.context.capsule_runtime is not None:
            self.context.capsule_runtime.refresh_protected_names()

    def _done(
        self,
        request_id: str,
        *,
        status: str,
        result: Any = None,
        error: Mapping[str, Any] | None = None,
        **fields: Any,
    ) -> None:
        payload: dict[str, Any] = {"status": str(status), **fields}
        if result is not None:
            payload["result"] = _strict_copy(result)
        if error is not None:
            payload["error"] = _strict_copy(dict(error))
        self.emitter.emit("done", request_id, **payload)

    async def _execute(self, request: dict[str, Any]) -> dict[str, Any]:
        request_id = str(request["id"])
        source = str(request.get("code") or "")
        admission = request.get("admission")
        if (
            not isinstance(admission, dict)
            or str(admission.get("schema") or "") != _ADMISSION_SCHEMA
            or str(admission.get("execution_id") or "") != request_id
            or int(admission.get("generation") or 0) != self.generation
        ):
            self.control_read_allowed.set()
            return dict(
                status="error",
                error={
                    "code": "invalid_execution_admission",
                    "message": "Execution admission is absent, stale, or malformed.",
                },
            )
        self.execution_count += 1
        filename = (
            f"<variant1-cell:{self.generation}:{self.execution_count}:"
            f"{request_id}>"
        )
        admission_token = self.context.bind_admission(admission)
        self.context.bridge.bind_execution_origin()
        self.context.capture_namespace_before()
        self.emitter.active(request_id)
        status = "ok"
        error: dict[str, Any] | None = None
        try:
            compiled, has_result = _compile_cell(source, filename, self.future_flags)
            _retain_cell_source(compiled, source)
            # Task.cancel() alone cannot interrupt synchronous compilation.
            # Order the evaluation decision with the reader's acceptance,
            # independently of when the process actually delivers SIGINT.
            with self._interrupt_lock:
                if self._signal_target == request_id or self.stopping:
                    raise asyncio.CancelledError
            self.future_flags |= compiled.co_flags & _FUTURE_FLAGS
            outcome = eval(compiled, self.context.namespace, self.context.namespace)
            if inspect.isawaitable(outcome):
                self.control_read_allowed.set()
                await outcome
            value = self.context.namespace.pop("_variant1_cell_result", None)
            if has_result and value is not None:
                self.context.namespace["_"] = value
                bundle, metadata = _mime_bundle(
                    value, max_bytes=self.rich_message_bytes
                )
                self.stream_budget.flush()
                self.emitter.emit(
                    "result",
                    request_id,
                    data=bundle,
                    metadata=metadata,
                    execution_count=self.execution_count,
                )
        except BaseException as exc:
            name = type(exc).__name__
            if isinstance(exc, (asyncio.CancelledError, KeyboardInterrupt)) and (
                self._signal_target == request_id or self.stopping
            ):
                status = "cancelled"
                error = {
                    "code": "kernel_cell_cancelled",
                    "name": name,
                    "message": "Cell cancelled by the host.",
                }
            else:
                status = "error"
                message = _safe_exception_text(exc)
                if isinstance(exc, asyncio.CancelledError) and not message:
                    message = "Python task cancelled."
                self.stream_budget.flush()
                self.emitter.emit(
                    "error",
                    request_id,
                    name=name,
                    message=message,
                    traceback=_clean_traceback(exc, filename),
                )
                error = {
                    "code": (
                        "capability_error"
                        if name == "Variant1CapabilityError"
                        else "python_exception"
                    ),
                    "name": name,
                    "message": message,
                }
        finally:
            with self._interrupt_lock:
                if self.active_id == request_id:
                    self._active_phase = "finishing"
            self._diagnostic("post:flush:start")
            self.stream_budget.finish(request_id)
            with suppress(Exception):
                sys.stdout.flush()
            with suppress(Exception):
                sys.stderr.flush()
            self._diagnostic("post:repair:start")
            with suppress(Exception):
                self.context.repair_protected_globals()
            self._diagnostic("post:delta:start")
            delta = None
            with suppress(Exception):
                delta = self.context.namespace_delta()
            if delta:
                self.emitter.emit("namespace_delta", request_id, content=delta)
            control = None
            with suppress(Exception):
                control = self.context.execution_control(request_id)
            if control:
                self.emitter.emit(
                    "execution_control", request_id, content=control
                )
            self._diagnostic("post:resource:start")
            with suppress(Exception):
                self.emitter.emit(
                    "resource_snapshot",
                    request_id,
                    content=self.context.resource_snapshot(),
                )
            self._diagnostic("post:reset:start")
            self.context.bridge.reset_execution_origin()
            self.context.reset_admission(admission_token)
            self._diagnostic("post:done")
            self.control_read_allowed.set()
        return dict(status=status, error=error, execution_count=self.execution_count)

    async def _control_operation(self, request: dict[str, Any]) -> dict[str, Any]:
        operation = str(request["type"])
        try:
            if operation == "mount":
                document = request.get("document")
                if not isinstance(document, dict):
                    raise ValueError("mount document must be an object")
                self.context.install_document(document)
                result = {"mounted": True}
            elif operation == "capsule_capture":
                result = self.context.capsule_runtime.capture(
                    request.get("payload")
                )
            elif operation == "capsule_inspect":
                result = self.context.capsule_runtime.inspect(
                    request.get("payload")
                )
            elif operation == "capsule_restore":
                payload = request.get("payload")
                if not isinstance(payload, dict):
                    raise ValueError("capsule restore payload must be an object")
                result = self.context.capsule_runtime.restore(payload)
            elif operation == "resource_snapshot":
                result = self.context.resource_snapshot()
            elif operation == "list_names":
                limit = max(1, min(int(request.get("limit") or 100), 500))
                names = sorted(self.context.user_namespace_identity())
                result = {
                    "names": names[:limit],
                    "omitted": max(0, len(names) - limit),
                }
            else:
                raise ValueError(f"unsupported control operation: {operation}")
            return dict(status="ok", result=result)
        except BaseException as exc:
            message = _safe_exception_text(exc)
            code = (
                "capsule_restore_unknown_effect"
                if operation == "capsule_restore" and isinstance(exc, CapsuleRestoreUnknownEffect)
                else "repl_control_error"
            )
            return dict(
                status="error",
                error={
                    "code": code,
                    "name": type(exc).__name__,
                    "message": message,
                },
            )

    async def _settle_active(self) -> None:
        task = self.active_task
        if task is None:
            return
        request_id = self.active_id
        try:
            terminal = await task
        except BaseException as exc:
            cancelled = isinstance(
                exc, (asyncio.CancelledError, KeyboardInterrupt)
            )
            message = _safe_exception_text(exc)
            terminal = dict(
                status="cancelled" if cancelled else "error",
                error={
                    "code": "kernel_cell_cancelled" if cancelled else "kernel_request_error",
                    "name": type(exc).__name__,
                    "message": message or "Request cancelled before completion.",
                },
            )
        finally:
            self.emitter.active(None)
            self.control_read_allowed.set()
            with self._interrupt_lock:
                self.in_flight.discard(request_id)
                self._queued_execution_ids.discard(request_id)
                self._pending_interrupts.discard(request_id)
                if self._signal_target == request_id:
                    self._signal_target = ""
                self.active_task = None
                self.active_id = ""
                self._active_phase = "idle"
        # A task can return normally but still settle as cancelled if a
        # synchronous call requested cancellation. Only the awaiter replies.
        self._done(request_id, **terminal)

    async def serve(self) -> int:
        self.loop = asyncio.get_running_loop()
        self._start_threads()
        self._install_runtime()
        profile = dict(self.context.runtime_profile)
        self.emitter.emit(
            "ready",
            None,
            protocol=REPL_PROTOCOL_SCHEMA,
            generation=self.generation,
            nonce=self.nonce,
            python_version=sys.version.split()[0],
            runtime_profile_digest=str(profile.get("digest") or ""),
            pid=os.getpid(),
        )
        request_waiter = asyncio.create_task(self.queue.get())
        while not self.stopping:
            waiters = {request_waiter}
            if self.active_task is not None:
                waiters.add(self.active_task)
            done, _pending = await asyncio.wait(
                waiters, return_when=asyncio.FIRST_COMPLETED
            )
            if self.active_task is not None and self.active_task in done:
                await self._settle_active()
            if request_waiter not in done:
                continue
            raw = request_waiter.result()
            request_waiter = asyncio.create_task(self.queue.get())
            if raw is _EOF:
                self.stopping = True
                if self.active_task is not None:
                    self.active_task.cancel()
                    await self._settle_active()
                break
            if isinstance(raw, dict) and raw.get("_protocol_error"):
                self.emitter.emit(
                    "diagnostic",
                    None,
                    code="malformed_request",
                    message=str(raw.get("_protocol_error"))[:1000],
                )
                continue
            try:
                request = validate_request(raw)
            except ReplProtocolError as exc:
                if isinstance(raw, dict) and str(raw.get("type") or "") == "execute":
                    self.control_read_allowed.set()
                request_id = str(raw.get("id") or "") if isinstance(raw, dict) else ""
                if request_id:
                    self._done(
                        request_id,
                        status="error",
                        error={
                            "code": "repl_protocol_error",
                            "message": str(exc),
                        },
                    )
                else:
                    self.emitter.emit(
                        "diagnostic",
                        None,
                        code="repl_protocol_error",
                        message=str(exc),
                    )
                continue
            request_id = str(request["id"])
            operation = str(request["type"])
            if request_id in self.in_flight:
                if operation == "execute":
                    self.control_read_allowed.set()
                self._done(
                    request_id,
                    status="error",
                    error={
                        "code": "duplicate_request_id",
                        "message": "REPL request id is already in flight.",
                    },
                )
                continue
            if operation == "interrupt":
                target = str(request.get("target_id") or "")
                matched = bool(
                    self.active_task is not None
                    and not self.active_task.done()
                    and target == self.active_id
                )
                if matched:
                    self._signal_target = target
                    self.active_task.cancel()
                self._done(
                    request_id,
                    status="ok",
                    result={"matched": matched, "target_id": target},
                )
                continue
            if operation == "shutdown":
                self.stopping = True
                if self.active_task is not None:
                    self.active_task.cancel()
                    await self._settle_active()
                self._done(request_id, status="ok", result={"shutdown": True})
                break
            if self.active_task is not None:
                if operation == "execute":
                    self.control_read_allowed.set()
                    with self._interrupt_lock:
                        self._queued_execution_ids.discard(request_id)
                self._done(
                    request_id,
                    status="error",
                    error={
                        "code": "repl_busy",
                        "message": "The persistent Python worker is busy.",
                    },
                )
                continue
            self.in_flight.add(request_id)
            if operation == "execute":
                signal.signal(signal.SIGINT, self._sigint_handler)
            handler = (
                self._execute(request)
                if operation == "execute"
                else self._control_operation(request)
            )
            task = asyncio.create_task(
                handler, name=f"variant1-repl:{operation}:{request_id}"
            )
            with self._interrupt_lock:
                self._queued_execution_ids.discard(request_id)
                self.active_id = request_id
                self.active_task = task
                self._active_phase = "executing" if operation == "execute" else "control"
                pending_interrupt = request_id in self._pending_interrupts
                if pending_interrupt:
                    self._pending_interrupts.discard(request_id)
                    self._signal_target = request_id
            if pending_interrupt:
                task.cancel()
        request_waiter.cancel()
        with suppress(BaseException):
            await request_waiter
        bridge = self.context.bridge
        if bridge is not None:
            with suppress(Exception):
                bridge._execution_origin.set(None)
        return 0


def _owner_watchdog() -> None:
    try:
        owner = int(os.environ.get("VARIANT1_KERNEL_PARENT_PID") or 0)
    except Exception:
        owner = 0
    if owner <= 0:
        return

    def watch() -> None:
        while True:
            time.sleep(1.0)
            alive = True
            try:
                import psutil

                alive = bool(psutil.pid_exists(owner))
            except Exception:
                try:
                    os.kill(owner, 0)
                except OSError:
                    alive = False
            if not alive:
                os._exit(71)

    threading.Thread(
        target=watch,
        name="variant1-repl-owner-watchdog",
        daemon=True,
    ).start()


def _report_boot_failure(inherited_stderr: int, exc: BaseException) -> None:
    """Write a boot failure to the host's inherited stderr, best effort.

    `inherited_stderr` is the handle duplicated from fd 2 before the private
    protocol pipes took it over, which is the host's worker.log. Ownership stays
    with the caller: closefd=False, because the caller's finally closes this
    descriptor and closing it twice can take out an unrelated open that reused
    the slot in between.

    Never raises. This runs while an exception is already propagating, and a
    failure to report must not replace the real one.
    """
    if inherited_stderr < 0:
        return
    with suppress(Exception):
        report = os.fdopen(
            inherited_stderr,
            "w",
            encoding="utf-8",
            errors="backslashreplace",
            closefd=False,
        )
        with report:
            report.write("VARIANT-1 kernel worker failed during boot or serve:\n")
            traceback.print_exception(type(exc), exc, exc.__traceback__, file=report)


def main() -> int:
    inherited_stderr = -1
    with suppress(OSError):
        inherited_stderr = os.dup(2)
    try:
        control, protocol, raw_stdout_fd, raw_stderr_fd = (
            _prepare_private_protocol_streams()
        )
        _owner_watchdog()
        worker = ReplWorker(
            control=control,
            protocol=protocol,
            raw_stdout_fd=raw_stdout_fd,
            raw_stderr_fd=raw_stderr_fd,
        )
        try:
            return asyncio.run(worker.serve())
        except KeyboardInterrupt:
            return 130
    except BaseException as exc:
        _report_boot_failure(inherited_stderr, exc)
        raise
    finally:
        if inherited_stderr >= 0:
            with suppress(OSError):
                os.close(inherited_stderr)


__all__ = ["ReplWorker", "main"]

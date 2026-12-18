from __future__ import annotations

import ctypes
from contextlib import AsyncExitStack
from functools import cache
import json
import os
from pathlib import Path

SELECTOR = "VARIANT1_RUST_MODEL_STREAM"


@cache
def selected_stream_library() -> ctypes.CDLL | None:
    setting = os.environ.get(SELECTOR)
    if setting is None:
        return None
    if not Path(setting).is_absolute():
        raise RuntimeError(f"{SELECTOR} requires an absolute library path")
    try:
        path = Path(setting).resolve(strict=True)
        if not path.is_file():
            raise OSError("expected a library file")
        library = ctypes.CDLL(str(path))
        version = library.variant1_model_stream_abi
        version.argtypes = []
        version.restype = ctypes.c_uint32
        if version() != 1:
            raise RuntimeError(f"{SELECTOR} requires model stream ABI 1")
        create = library.variant1_model_stream_new
        create.argtypes = [ctypes.c_size_t]
        create.restype = ctypes.c_void_p
        feed = library.variant1_model_stream_feed
        feed.argtypes = [
            ctypes.c_void_p, ctypes.c_char_p, ctypes.c_size_t, ctypes.c_bool,
            ctypes.POINTER(ctypes.c_size_t),
        ]
        feed.restype = ctypes.c_void_p
        free = library.variant1_model_stream_free
        free.argtypes = [ctypes.c_void_p]
        free.restype = None
    except (AttributeError, OSError, ValueError) as exc:
        raise RuntimeError(f"Cannot load {SELECTOR}: {exc}") from exc
    return library


class PendingToolCalls:
    def __init__(self, sink):
        self.sink = sink
        self.events = []
        self.accepted = False

    def add_openai_delta(self, calls):
        self.events.append(calls)

    def commit(self):
        if self.accepted:
            self.accepted = False
            for calls in self.events:
                self.sink.add_openai_delta(calls)


def pending_tools(sink):
    if sink is not None and selected_stream_library() is not None:
        return PendingToolCalls(sink)
    return None


class ChatStream:
    def __init__(self, decoder, tool_sink, diagnostics):
        self._stack = AsyncExitStack()
        self.decoder = decoder
        self.tool_sink = tool_sink
        self.diagnostics = diagnostics
        self.library = selected_stream_library()
        self.handle = None

    async def __aenter__(self):
        if self.library is not None:
            self.handle = self.library.variant1_model_stream_new(self.decoder.max_frame_chars)
            if not self.handle:
                raise RuntimeError("Could not start the model stream decoder")
        return self

    async def __aexit__(self, *_args):
        try:
            await self._stack.aclose()
        finally:
            if self.handle:
                self.library.variant1_model_stream_free(self.handle)
                self.handle = None

    def events(self, response):
        binary = self.library is not None and callable(getattr(response, "aiter_bytes", None))
        source = response.aiter_bytes() if binary else response.aiter_lines()
        if self.library is not None and callable(getattr(source, "aclose", None)):
            self._stack.push_async_callback(source.aclose)
        events = self._events(source, binary)
        self._stack.push_async_callback(events.aclose)
        return events

    async def _events(self, source, binary):
        if self.library is None:
            async for line in source:
                event = self.decoder.decode_line(line)
                if event is None:
                    continue
                if event.done:
                    break
                obj = event.payload or {}
                choices = obj.get("choices") or []
                if obj.get("error") or not choices:
                    yield obj, None
                    continue
                choice = choices[0]
                delta = choice.get("delta") or {}
                reasoning = next((value for value in (
                    delta.get("reasoning_content"), delta.get("reasoning"), delta.get("thinking"),
                ) if isinstance(value, str) and value), "")
                yield obj, dict(delta, reasoning=reasoning, finish_reason=choice.get("finish_reason"))
            return
        async for chunk in source:
            if not binary:
                chunk = (chunk.encode() if isinstance(chunk, str) else chunk) + b"\n"
            for offset in range(0, len(chunk), 65536):
                for event in self._feed(chunk[offset:offset + 65536]):
                    yield event
                if self.decoder.terminal_kind == "done":
                    break
            if self.decoder.terminal_kind == "done":
                break
        for event in self._feed(b"", end=True):
            yield event

    def _feed(self, chunk, *, end=False):
        length = ctypes.c_size_t()
        data = self.library.variant1_model_stream_feed(
            self.handle, chunk, len(chunk), end, ctypes.byref(length),
        )
        if not data:
            raise RuntimeError("Native model stream decoder failed")
        batch = json.loads(ctypes.string_at(data, length.value))
        stats = batch["diagnostics"]
        decoder = self.decoder
        decoder.data_lines = stats["data_lines"]
        decoder.json_events = stats["json_events"]
        decoder.malformed_events = stats["malformed_events"]
        decoder.terminal_kind = stats["terminal_kind"]
        decoder.saw_terminal = bool(decoder.terminal_kind)
        if decoder.saw_terminal:
            decoder.end_reason = "terminal"
        for event in batch["events"]:
            yield event["metadata"], event["delta"]
        error = batch["error"]
        if error == "oversized_event":
            decoder.end_reason = error
            raise ValueError("OpenAI stream event exceeds the bounded frame size")
        if error == "incomplete_eof":
            decoder.end_reason = error
            return
        if error:
            decoder.end_reason = "provider_error"
            raise ValueError("Provider returned an invalid model stream")
        if not end:
            return
        disposition = batch["disposition"]
        if disposition in ("aborted", "error", "truncated", "truncated_tools"):
            from assistant_turn import normalized_stop_reason
            if self.diagnostics is None:
                if disposition in ("aborted", "error"):
                    decoder.end_reason = "provider_error"
                    raise ValueError(f"Provider ended the model stream with {disposition}")
            else:
                reason = "length" if disposition.startswith("truncated") else disposition
                if normalized_stop_reason(self.diagnostics.finish_reason, has_tool_calls=True) != reason:
                    self.diagnostics.note_finish_reason(reason)
        if isinstance(self.tool_sink, PendingToolCalls):
            self.tool_sink.accepted = disposition == "tools" or (
                disposition == "truncated_tools" and self.diagnostics is not None
            )

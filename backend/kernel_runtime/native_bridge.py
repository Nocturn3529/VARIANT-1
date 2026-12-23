from __future__ import annotations

import asyncio
from concurrent.futures import Future, ThreadPoolExecutor
from contextlib import nullcontext
from contextvars import copy_context
import ctypes
from functools import cache
from typing import Any, Callable, Iterator
from weakref import finalize

from core_invariants import canonical_json_bytes
from rust_host_services import selected_library

from .bridge_protocol import BridgeProtocolError, decode_frame


_WORKERS = 4


@cache
def _executor() -> ThreadPoolExecutor:
    return ThreadPoolExecutor(max_workers=_WORKERS, thread_name_prefix="variant1-bridge")


class _Config(ctypes.Structure):
    _fields_ = [
        ("secret", ctypes.c_char_p), ("secret_len", ctypes.c_size_t),
        ("nonce", ctypes.c_char_p), ("nonce_len", ctypes.c_size_t),
        ("generation", ctypes.c_uint64), ("limit", ctypes.c_size_t),
    ]


class _Output(ctypes.Structure):
    _fields_ = [
        ("data", ctypes.c_void_p), ("length", ctypes.c_size_t), ("owner", ctypes.c_void_p),
    ]


@cache
def _bindings(library: ctypes.CDLL) -> ctypes.CDLL:
    output = ctypes.POINTER(_Output)
    for function in (library.variant1_bridge_verify, library.variant1_bridge_response):
        function.argtypes = [ctypes.POINTER(_Config), ctypes.c_char_p, ctypes.c_size_t, output]
        function.restype = ctypes.c_int32
    library.variant1_bridge_next.argtypes = [output]
    library.variant1_bridge_next.restype = ctypes.c_int32
    library.variant1_bridge_free.argtypes = [output]
    library.variant1_bridge_free.restype = None
    return library


def _check(code: int) -> None:
    if code:
        raise BridgeProtocolError({
            1: "invalid native bridge configuration",
            2: "bridge frame length is not admitted",
            3: "bridge frame authentication failed",
            4: "bridge schema revision is unsupported",
            5: "bridge generation nonce is stale",
            6: "bridge frame must decode to an object",
            7: "bridge request ID is invalid",
            8: "bridge frame is not valid UTF-8 JSON",
        }.get(code, "native bridge operation failed"))


class _Frames:
    def __init__(self, library: ctypes.CDLL, config: _Config, operation: Any, body: bytes):
        self._output = _Output()
        self._next = library.variant1_bridge_next
        self.close = finalize(self, library.variant1_bridge_free, ctypes.byref(self._output))
        _check(operation(ctypes.byref(config), body, len(body), ctypes.byref(self._output)))

    def __iter__(self) -> Iterator[bytes]:
        while self._output.length:
            yield ctypes.string_at(self._output.data, self._output.length)
            _check(self._next(ctypes.byref(self._output)))

    async def write_to(self, writer: asyncio.StreamWriter) -> None:
        try:
            for frame in self:
                writer.write(frame)
                await asyncio.wait_for(writer.drain(), timeout=5.0)
        finally:
            self.close()


def _discard_unsent(future: Future[_Frames]) -> None:
    if not future.cancelled() and future.exception() is None:
        future.result().close()


class NativeBridge:
    def __init__(self, library: ctypes.CDLL, secret: bytes, nonce: str, generation: int, limit: int):
        self._library = _bindings(library)
        encoded = nonce.encode("utf-8")
        self._config = _Config(secret, len(secret), encoded, len(encoded), generation, limit)
        self._verifiers = asyncio.Semaphore(_WORKERS)
        self._streams = asyncio.Semaphore(_WORKERS)

    @classmethod
    def selected(cls, secret: bytes, nonce: str, generation: int, limit: int) -> NativeBridge | None:
        library = selected_library()
        return cls(library, secret, nonce, generation, limit) if library is not None else None

    def verify(self, body: bytes) -> dict[str, Any]:
        frames = _Frames(self._library, self._config, self._library.variant1_bridge_verify, body)
        try:
            return decode_frame(next(iter(frames)))
        finally:
            frames.close()

    def response(self, payload: dict[str, Any]) -> _Frames:
        return _Frames(
            self._library, self._config, self._library.variant1_bridge_response,
            canonical_json_bytes(payload),
        )

    async def authenticate(self, body: bytes) -> dict[str, Any]:
        if len(body) > 64 * 1024:
            async with self._verifiers:
                return await asyncio.get_running_loop().run_in_executor(_executor(), self.verify, body)
        return self.verify(body)

    async def _prepare_result(self, payload: dict[str, Any]) -> _Frames:
        pending = _executor().submit(copy_context().run, self.response, payload)
        try:
            return await asyncio.wrap_future(pending)
        except asyncio.CancelledError:
            pending.add_done_callback(_discard_unsent)
            raise

    async def write_response(
        self, writer: asyncio.StreamWriter, payload: dict[str, Any],
        on_error: Callable[[str, Exception], dict[str, Any]],
    ) -> None:
        bulk = "result" in payload or "results" in payload
        async with (self._streams if bulk else nullcontext()):
            try:
                frames = await self._prepare_result(payload) if bulk else self.response(payload)
            except Exception as exc:
                frames = self.response(on_error(payload["request_id"], exc))
            await frames.write_to(writer)

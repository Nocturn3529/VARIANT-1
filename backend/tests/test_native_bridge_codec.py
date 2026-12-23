"""Check the host ABI and transport against the unchanged Python wire format."""

import asyncio
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, suppress
import os
import threading

import pytest

from kernel_runtime import bridge_protocol as protocol
from kernel_runtime.bridge import KernelBridgeServer
from kernel_runtime.native_bridge import NativeBridge
from kernel_runtime.wire_values import pack_value


SECRET = b"\0binary\xffkey\0"
IDENTITY = {"schema": protocol.BRIDGE_SCHEMA, "nonce": "abc-Ω", "generation": 7, "request_id": "request"}
native = pytest.mark.skipif(
    "VARIANT1_RUST_HOST_SERVICES" not in os.environ, reason="Requires the Rust host services library",
)


def codec(limit=1024):
    value = NativeBridge.selected(SECRET, IDENTITY["nonce"], IDENTITY["generation"], limit)
    assert value is not None
    return value


def server(invoke):
    return KernelBridgeServer(
        secret=SECRET, nonce=IDENTITY["nonce"], generation=IDENTITY["generation"],
        invoke_handler=invoke, max_frame_bytes=1024,
    )


def python_frames(payload, limit):
    signed = protocol.sign_envelope(SECRET, payload)
    return [
        protocol.encode_frame(frame, max_bytes=limit)
        for frame in protocol.response_frames(signed, secret=SECRET, max_bytes=limit)
    ]


@native
@pytest.mark.parametrize("fields", [
    {"ok": True, "handshake": protocol.BRIDGE_HANDSHAKE},
    {"in_flight": True, "waiting_for_user": True},
    {"ok": False, "request_id": "", "error": {"code": "bridge_host_error", "message": "TimeoutError"}},
    {"ok": True, "result": pack_value({
        "text": "a\r\n字\0🌍\t" * 2500, "raw": bytes(range(256)) * 12,
        "numbers": [-0.0, 1e-7, 1e15, 2**256], "literal": {"$variant1_bytes": "plain"},
    })},
])
def test_python_and_native_frames_are_byte_identical(fields):
    payload = {**IDENTITY, **fields}
    bridge = codec()
    expected = python_frames(payload, 1024)
    with closing(bridge.response(payload)) as frames:
        assert list(frames) == expected
    for frame in expected:
        assert len(frame) == int.from_bytes(frame[:4], "big") + 4
        assert bridge.verify(frame[4:]) == protocol.verify_envelope(
            SECRET, protocol.decode_frame(frame[4:]), expected_nonce=IDENTITY["nonce"],
        )


@native
@pytest.mark.parametrize("extra", [0, 1])
def test_exact_frame_limit_counts_mac_and_utf8_but_not_prefix(extra):
    value = {**IDENTITY, "ok": True, "result": "🌐"}
    value["result"] += "z" * (1024 + extra - len(protocol.canonical_json(protocol.sign_envelope(SECRET, value))))
    with closing(codec().response(value)) as frames:
        raw = list(frames)
    assert raw == python_frames(value, 1024)
    assert (len(raw) == 1) == (extra == 0)


@native
async def test_cancel_stalled_streams_releases_native_storage_and_preserves_control(monkeypatch):
    instance = server(None)
    cursors = []
    original = instance._native.response
    ready = asyncio.Event()
    writing = 0

    def collect(payload):
        frames = original(payload)
        cursors.append(frames)
        return frames

    class Blocked:
        def write(self, frame):
            assert frame

        async def drain(self):
            nonlocal writing
            writing += 1
            if writing == 4:
                ready.set()
            await asyncio.Future()

    monkeypatch.setattr(instance._native, "response", collect)
    payload = {**IDENTITY, "ok": True, "result": "x" * 15000}
    pending = [asyncio.create_task(instance._send(Blocked(), payload)) for _ in range(8)]
    try:
        await asyncio.wait_for(ready.wait(), 2)
        assert len(cursors) == 4
        control = instance._response("ctrl", ok=True, active=True)

        class Ready:
            def write(self, frame):
                assert frame == python_frames(control, 1024)[0]

            async def drain(self):
                pass

        await asyncio.wait_for(instance._send(Ready(), control), 1)
        assert len(cursors) == 5 and not cursors[-1].close.alive
    finally:
        for item in pending:
            item.cancel()
        await asyncio.gather(*pending, return_exceptions=True)
    assert not any(cursor.close.alive for cursor in cursors)


@native
async def test_cancel_during_native_preparation_frees_unclaimed_response(monkeypatch):
    instance = server(None)
    prepare = instance._native.response
    loop = asyncio.get_running_loop()
    allocated = asyncio.Event()
    release = threading.Event()
    cursors = []

    def hold(payload):
        frames = prepare(payload)
        cursors.append(frames)
        loop.call_soon_threadsafe(allocated.set)
        release.wait(5)
        return frames

    monkeypatch.setattr(instance._native, "response", hold)
    payload = {**IDENTITY, "ok": True, "result": "x" * 15000}
    pending = asyncio.create_task(instance._send(None, payload))
    try:
        await asyncio.wait_for(allocated.wait(), 2)
        pending.cancel()
        with pytest.raises(asyncio.CancelledError):
            await asyncio.wait_for(pending, 1)
    finally:
        release.set()
    async with asyncio.timeout(2):
        while cursors[0].close.alive:
            await asyncio.sleep(0.005)


@native
async def test_bridge_does_not_wait_for_busy_handler_pool(monkeypatch):
    loop = asyncio.get_running_loop()
    submit = loop.run_in_executor
    release = threading.Event()
    value = {**IDENTITY, "ok": True, "result": "x" * 70000}
    body = protocol.canonical_json(protocol.sign_envelope(SECRET, value))
    bridge = codec(len(body))

    class Writer:
        def write(self, frame):
            assert frame[4:] == body

        async def drain(self):
            pass

    with ThreadPoolExecutor(max_workers=1) as busy:
        blocked = submit(busy, release.wait, 5)
        monkeypatch.setattr(loop, "run_in_executor", lambda pool, *args: submit(pool or busy, *args))
        try:
            async with asyncio.timeout(2):
                assert await bridge.authenticate(body) == value
                await bridge.write_response(Writer(), value, lambda *args: pytest.fail("unexpected failure"))
        finally:
            release.set()
            await blocked


async def test_close_with_incomplete_request_and_stalled_multipart(monkeypatch):
    async def invoke(request):
        return {"ok": True, "result": "x" * 12000}

    instance = server(invoke)
    endpoint = await instance.start()
    instance._handshaken = True
    stalled = asyncio.Event()
    drain = asyncio.StreamWriter.drain
    sent = 0

    async def stop_after_header(writer):
        nonlocal sent
        if writer.get_extra_info("sockname") == endpoint:
            sent += 1
            if sent == 2:
                stalled.set()
                await asyncio.Future()
        await drain(writer)

    monkeypatch.setattr(asyncio.StreamWriter, "drain", stop_after_header)
    _, partial = await asyncio.open_connection(*endpoint)
    _, blocked = await asyncio.open_connection(*endpoint)
    try:
        partial.write(b"\0")
        request = protocol.sign_envelope(SECRET, {**IDENTITY, "op": "invoke"})
        await protocol.write_async_frame(blocked, request)
        await asyncio.wait_for(stalled.wait(), 2)
        await asyncio.wait_for(instance.close(), 2)
        assert not instance._handlers and not instance._active
    finally:
        for writer in (partial, blocked):
            writer.close()
            with suppress(OSError):
                await writer.wait_closed()
        await instance.close()


async def test_conversion_error_is_signed_and_never_reinvoked():
    calls = []

    class Broken:
        def to_dict(self):
            raise RuntimeError("fixture conversion failed")

    async def invoke(request):
        calls.append(request["request_id"])
        return {"ok": True, "result": Broken()}

    instance = server(invoke)
    endpoint = await instance.start()
    instance._handshaken = True
    reader, writer = await asyncio.open_connection(*endpoint)
    try:
        request = protocol.sign_envelope(SECRET, {**IDENTITY, "op": "invoke"})
        await protocol.write_async_frame(writer, request)
        raw = await asyncio.wait_for(protocol.read_async_frame(reader), 2)
        response = protocol.verify_envelope(SECRET, raw, expected_nonce=IDENTITY["nonce"])
        assert response["error"] == {"code": "bridge_host_error", "message": "fixture conversion failed"}
        assert response["request_id"] == IDENTITY["request_id"]
        assert calls == [IDENTITY["request_id"]]
    finally:
        writer.close()
        await writer.wait_closed()
        await instance.close()

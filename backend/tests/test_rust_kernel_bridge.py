"""Exercise the selected host codec against the Python bridge client and worker."""

import asyncio
from contextlib import asynccontextmanager
from dataclasses import replace
import hashlib
import os
from types import SimpleNamespace

import pytest

from kernel_runtime import bridge, bridge_protocol as protocol
from kernel_runtime.worker_bridge import KernelBridgeClient
from test_kernel_runtime import kernel_stack  # noqa: F401


pytestmark = pytest.mark.skipif(
    "VARIANT1_RUST_HOST_SERVICES" not in os.environ,
    reason="Set VARIANT1_RUST_HOST_SERVICES to the native host services library",
)


@pytest.fixture(autouse=True)
def require_native_host(monkeypatch):
    def fallback(*args, **kwargs):
        raise AssertionError("Selected host bridge fell back to the Python codec")

    for name in ("verify_envelope", "sign_envelope", "write_async_frame", "write_async_response"):
        monkeypatch.setattr(bridge, name, fallback)


async def test_worker_receives_multipart_result_once_and_retains_generation(kernel_stack):
    manager, runtimes, _ = kernel_stack
    manager.limits = replace(manager.limits, bridge_max_frame_bytes=8192)
    chat = "native-bridge"
    effects = []
    payload = bytes(range(256)) * 512

    async def read_file(args):
        effects.append(args["path"])
        return payload

    manager.broker.registry.get("read_file").handler = read_file
    runtimes.ensure_runtime(chat, is_new=True)
    manager.catalog_service.select(chat, "build")
    try:
        first = await manager.execute(
            chat_id=chat, run_id="first", outer_tool_call_id="first-call",
            code=(
                "import os, hashlib\n"
                "assert 'VARIANT1_RUST_HOST_SERVICES' not in os.environ\n"
                "retained = await tools.read_file.async_(path='one-東京')\n"
                "print(os.getpid())"
            ),
        )
        assert first.ok, first.to_dict()
        assert manager._leases[chat].bridge._native is not None
        second = await manager.execute(
            chat_id=chat, run_id="second", outer_tool_call_id="second-call",
            code="print(os.getpid(), hashlib.sha256(retained).hexdigest())",
        )
        assert second.ok, second.to_dict()
        assert second.generation == first.generation
        assert second.output.text().split() == [
            first.output.text().strip(), hashlib.sha256(payload).hexdigest(),
        ]
        assert effects == ["one-東京"]
    finally:
        await manager.shutdown()


@asynccontextmanager
async def connected_client(invoke):
    identity = dict(secret=b"native-bridge", nonce="generation-two", generation=2)
    server = bridge.KernelBridgeServer(**identity, invoke_handler=invoke, wait_heartbeat_s=.02)
    assert server._native is not None
    host, port = await server.start()
    try:
        client = KernelBridgeClient(
            **identity, host=host, port=port, kernel=SimpleNamespace(), timeout_s=3,
        )
        await asyncio.to_thread(client.handshake)
        assert server.handshaken
        yield client
    finally:
        await server.close()


@asynccontextmanager
async def send_frame(client, frame):
    async with asyncio.timeout(5):
        reader, writer = await asyncio.open_connection(client.host, client.port)
        try:
            await protocol.write_async_frame(writer, frame)
            yield reader
        finally:
            writer.close()
            await writer.wait_closed()


async def test_rejected_requests_cannot_invoke_or_reserve_the_request_id():
    calls = []
    args = {"text": "東京" * 14_000}

    async def invoke(request):
        calls.append((request["request_id"], request["args"]))
        return {"ok": True}

    request = dict(
        op="invoke", request_id="shared", execution_id="cell", outer_tool_call_id="outer", args=args,
    )
    async with connected_client(invoke) as client:
        _, valid = client._signed_request(request)
        for frame, response_id in (
            ({**valid, "execution_id": "altered-after-signing"}, ""),
            (protocol.sign_envelope(client.secret, {**valid, "schema": "unsupported"}), ""),
            (protocol.sign_envelope(client.secret, {**valid, "nonce": "generation-one"}), ""),
            (protocol.sign_envelope(client.secret, {**valid, "generation": 1}), "shared"),
        ):
            async with send_frame(client, frame) as reader:
                raw = await protocol.read_async_frame(reader)
                response = protocol.verify_envelope(client.secret, raw, expected_nonce=client.nonce)
                assert response["generation"] == client.generation
                assert response["request_id"] == response_id
                assert response["ok"] is False
                assert response["error"]["code"] == "bridge_protocol_error"
        assert calls == []
        assert (await client._roundtrip_async(request))["ok"] is True
        assert calls == [("shared", args)]


async def test_user_wait_preserves_request_ownership_until_authenticated_cancellation():
    origin = dict(execution_id="cell", outer_tool_call_id="outer")
    request = dict(op="invoke", request_id="active", **origin)
    pause = asyncio.Event()
    calls = []

    async def invoke(admitted):
        cancellation = admitted["_bridge_cancel_event"]
        calls.append(admitted["execution_id"])
        if admitted["execution_id"] == "next":
            return {"ok": not cancellation.is_set()}
        await pause.wait()
        admitted["_bridge_user_wait"].set()
        await cancellation.wait()
        return {"ok": False, "error": {"code": "cancelled"}}

    async with connected_client(invoke) as client:
        request_id, frame = client._signed_request(request)
        async with send_frame(client, frame) as reader:
            async def receive():
                return client._verified_response(await protocol.read_async_frame(reader), request_id)

            try:
                progress = await receive()
                assert progress["in_flight"] is True and progress["waiting_for_user"] is False
            finally:
                pause.set()
            while not progress["waiting_for_user"]:
                progress = await receive()
                assert progress["in_flight"] is True

            async with send_frame(client, frame) as other:
                duplicate = client._verified_response(await protocol.read_async_frame(other), request_id)
            assert duplicate["error"]["code"] == "duplicate_request_in_flight"
            changed = await client._roundtrip_async({**request, "args": {"changed": True}})
            assert changed["error"]["code"] == "duplicate_request_conflict"
            cancel = dict(op="cancel", target_request_id=request_id, **origin)
            rejected = await client._roundtrip_async({**cancel, "execution_id": "other"})
            assert rejected["error"]["code"] == "cancel_origin_mismatch"
            accepted = await client._roundtrip_async(cancel)
            assert accepted["ok"] is True and accepted["active"] is True
            while (response := await receive()).get("in_flight"):
                assert response["waiting_for_user"] is True
            assert response["error"]["code"] == "cancelled"

        fresh = await client._roundtrip_async({**request, "execution_id": "next"})
        assert fresh["ok"] is True
        assert calls == ["cell", "next"]

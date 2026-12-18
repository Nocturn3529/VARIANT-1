"""Shared wire examples for the Python and Rust hosts. No cell is executed."""

import asyncio
import io
import json
from pathlib import Path

import pytest

from kernel_runtime import bridge_protocol as bridge
from kernel_runtime import repl_protocol as repl


FIXTURES = json.loads(
    (Path(__file__).parent / "fixtures" / "kernel_protocol.json").read_text(encoding="utf-8")
)


@pytest.mark.parametrize("case", FIXTURES["repl"], ids=lambda case: case["name"])
def test_repl_frame_directions(case):
    raw = case["line"].encode("utf-8")
    frame = repl.read_line(io.BytesIO(raw))
    assert frame == json.loads(raw)
    assert repl.encode_line(frame) == raw
    accepted = []
    for role, validate in (("request", repl.validate_request), ("event", repl.validate_event)):
        try:
            validated = validate(frame)
        except repl.ReplProtocolError:
            continue
        assert validated == frame
        accepted.append(role)
    assert accepted == case["accept"]


@pytest.mark.parametrize("name", FIXTURES["malformed_hex"])
def test_malformed_repl_line(name):
    raw = bytes.fromhex(FIXTURES["malformed_hex"][name])
    with pytest.raises(repl.ReplProtocolError):
        repl.read_line(io.BytesIO(raw))


@pytest.mark.parametrize("case", FIXTURES["bridge"]["frames"], ids=lambda case: case["name"])
async def test_signed_bridge_frame(case):
    key = FIXTURES["bridge"]["key_utf8"].encode("utf-8")
    nonce = FIXTURES["bridge"]["nonce"]
    body = case["body_utf8"].encode("utf-8")
    wire = bytes.fromhex(case["prefix_hex"]) + body
    reader = asyncio.StreamReader()
    reader.feed_data(wire)
    reader.feed_eof()
    signed = await bridge.read_async_frame(reader)
    assert reader.at_eof()
    assert signed == json.loads(body)
    payload = bridge.verify_envelope(key, signed, expected_nonce=nonce)
    if payload.get("op") == "handshake":
        assert payload["handshake"] == bridge.BRIDGE_HANDSHAKE
    assert bridge.sign_envelope(key, payload) == signed
    assert bridge.encode_frame(signed, max_bytes=bridge.DEFAULT_MAX_FRAME_BYTES) == wire

    with pytest.raises(bridge.BridgeProtocolError, match="authentication"):
        bridge.verify_envelope(key, {**signed, "request_id": "changed"}, expected_nonce=nonce)
    with pytest.raises(bridge.BridgeProtocolError, match="nonce"):
        bridge.verify_envelope(key, signed, expected_nonce="next-generation")

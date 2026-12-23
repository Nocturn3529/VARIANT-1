"""A default selection must still refer to the reviewed local model when saved."""

import json

import pytest

from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_local import configure, local, select, simulator


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def options(ws, chat, request):
    ws.send(json.dumps({"type": "model:options", "id": chat, "request_id": request}))
    return frame(ws, "model:options", session_id=chat, request_id=request)


def change(ws, request, **fields):
    ws.send(json.dumps({"type": "mode:set", "scope": "default", "mode": "local",
                        "request_id": request, **fields}))
    return frame(ws, "mode:ack", request_id=request)


def test_second_window_switch_invalidates_a_reviewed_local_default(tmp_path, simulator):
    directory, paths, settings = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host, host.ws() as first, host.ws() as second:
        chat = native_session(first)
        seen = options(first, chat, "before")
        assert seen["local_model"] == paths["first"]
        assert native_session(second) == chat
        select(second, chat, paths["second"], "switch", True)
        current = settings.read_bytes()
        assert json.loads(current)["local"]["model"] == paths["second"]
        starts = (directory / "starts").read_bytes()
        stale = change(first, "save", expected_local_model=seen["local_model"])
        assert stale["status"] == "rejected" and stale["code"] == "local_model_changed"
        assert settings.read_bytes() == current
        fresh = options(first, chat, "refresh")
        assert seen["local_default_guard"] is fresh["local_default_guard"] is True
        assert fresh["local_model"] == paths["second"]
        accepted = change(first, "verified", expected_local_model=fresh["local_model"])
        assert accepted["status"] == "applied"
        assert accepted["route"] == {"mode": "local", "provider": "local", "model": paths["second"]}
        assert (directory / "starts").read_bytes() == starts
        assert local(first, "eject", "stop")["status"] == "ejected"


def test_default_guard_rejects_wrong_types_routes_and_detached_writes(tmp_path, simulator):
    directory, paths, settings = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        before = settings.read_bytes()
        for n, invalid in enumerate([None, True, [], {}, "", "first.gguf", paths["first"] + " "]):
            rejected = change(ws, f"invalid-{n}", expected_local_model=invalid)
            assert rejected["status"] == "rejected" and rejected["code"] == "local_model_changed"
        assert change(ws, "cloud", mode="cloud", expected_local_model=paths["first"])["status"] == "rejected"
        select(ws, chat, paths["second"], "session", False, expected_local_model=paths["first"])
        with host.ws(f"&view_role=detached_chat&view_chat_id={chat}") as detached:
            assert native_session(detached) == chat
            assert not options(detached, chat, "detached").get("local_default_guard")
            assert change(detached, "pinned", expected_local_model=paths["first"])["code"] == "main_deck_required"
        assert settings.read_bytes() == before
        assert change(ws, "older-client")["route"]["model"] == paths["first"]
        assert not (directory / "starts").exists()

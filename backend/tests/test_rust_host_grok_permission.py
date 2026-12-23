"""Manual, short-lived decisions on an isolated attached stdio client."""

import json
import time

import pytest

from tests.test_rust_host import native_session
from tests.test_rust_host_grok_control import (
    attach, controlled, ended, methods, pytestmark, review, shim,
)
from tests.test_rust_host_grok_setup import grok, status
from tests.test_rust_host_peer_updates import new_chat, request


def start(g, ws, chat, mode):
    (g.home / "mode").write_text(mode)
    grant = review(ws, chat)
    assert attach(ws, chat, grant)["ok"]
    return grant


def pending(ws, chat):
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        data = status(ws, chat)
        assert data["guarded_connect"] and data["guarded_permission"]
        if data["pending_permissions"]:
            row, = data["pending_permissions"]
            active, = data["items"]
            assert active["controller_connected"] and active["controller_id"] == row["controller_id"]
            return row
        time.sleep(.02)
    pytest.fail("Missing permission")


def answer(ws, chat, rid, row, grant, option, **override):
    fields = dict(binding_id=row["binding_id"], confirmed=True, option_id=option,
                  permission_id=row["permission_id"], expected_profile_id=grant["profile_id"],
                  expected_controller_id=row["controller_id"], expected_connection_epoch=row["connection_epoch"])
    return request(ws, "grok:permission", chat, rid, **{**fields, **override})[0]


@pytest.mark.parametrize("choice", ["once", "no"])
def test_only_reviewed_once_options_reach_the_live_client(controlled, choice):
    g, ws, chat = controlled
    grant = start(g, ws, chat, "permission")
    row = pending(ws, chat)
    assert row["binding_id"] == grant["binding_id"] and row["session_id"] == grant["session_id"]
    assert row["connection_epoch"] == grant["connection_epoch"] and 0 < row["expires_in_ms"] <= 60_000
    assert [v["optionId"] for v in row["options"]] == ["once", "no"]
    assert json.loads(row["tool_call"]) == {"toolCallId":"action_6", "title":"Inspect private folder Ω",
                                            "kind":"read", "rawInput":{"scope":"folder", "name":"file"}}
    with g.host.ws() as other:
        assert native_session(other) == chat
        state = status(other, chat)
        assert state["pending_permissions"] == [] and "Inspect private folder" not in json.dumps(state)
        assert not answer(other, chat, "other", row, grant, choice)["ok"]
    for field, value in [("binding_id", "session_else"), ("confirmed", False),
                         ("permission_id", "a"*48), ("expected_connection_epoch", row["connection_epoch"] + 1),
                         ("expected_profile_id", "1"*32), ("expected_controller_id", "2"*48),
                         ("unexpected", True), ("option_id", "remember")]:
        response = answer(ws, chat, "wrong-" + field, row, grant, choice, **{field:value})
        assert not response["ok"] and response["error"]["commit_state"] == "not_committed"
    assert pending(ws, chat)["permission_id"] == row["permission_id"]
    assert methods(g) == ["initialize", "_x.ai/sessions/list", "session/resume"]
    response = answer(ws, chat, "consent", row, grant, choice)
    assert response["ok"], response
    assert response["result"] == {
        **{k:row[k] for k in ("permission_id", "controller_id", "connection_epoch", "session_id", "binding_id")},
        "profile_id":grant["profile_id"], "viewer_chat_id":chat, "accepted":True, "option_id":choice,
    }
    assert not answer(ws, chat, "duplicate", row, grant, choice)["ok"]
    assert not status(ws, chat)["pending_permissions"]
    deadline = time.monotonic() + 3
    while len(methods(g)) < 4 and time.monotonic() < deadline:
        time.sleep(.02)
    assert methods(g)[3:] == [{"jsonrpc":"2.0","id":"rpc.1",
                              "result":{"outcome":{"outcome":"selected","optionId":choice}}}]


@pytest.mark.parametrize("mode", ["cross", "persistent", "duplicate", "kind", "big", "bidi", "replay", "overlap", "keys"])
def test_ambiguous_or_unsupported_permissions_end_only_the_client(controlled, mode):
    g, ws, chat = controlled
    start(g, ws, chat, "permission-" + mode)
    ended(g)
    assert g.leader.poll() is None and len(methods(g)) == 3
    assert status(ws, chat)["pending_permissions"] == []


@pytest.mark.parametrize("event", ["endpoint", "view", "reused"])
def test_lost_authority_or_replayed_rpc_cannot_send_a_second_decision(controlled, event):
    g, ws, chat = controlled
    grant = start(g, ws, chat, "permission-reused")
    row = pending(ws, chat)
    if event == "endpoint":
        g.endpoint.unlink()
    elif event == "view":
        assert new_chat(ws, "leave") != chat
    else:
        assert answer(ws, chat, "allow", row, grant, "once")["ok"]
    assert not answer(ws, chat, "stale", row, grant, "once")["ok"]
    ended(g)
    assert len(methods(g)) == (4 if event == "reused" else 3)

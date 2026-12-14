"""Close only the approved headless session, keeping the saved chat preference."""

import json
from uuid import uuid4

import pytest

from tests.test_rust_host import BINARY, frame, native_session, provider, running, submit
from tests.test_rust_host_browser_settings import request
from tests.test_rust_host_managed_browser import CHOICE, site, tool
from tests.test_rust_host_managed_only import choose, chromium, receive, register, state

pytestmark = pytest.mark.skipif(not BINARY, reason="requires a Rust host")


def revoke(ws, sid, revision=1, **overrides):
    ticket = str(uuid4())
    fields = dict(scope="chat", expected_revision=revision, chat_id=sid, confirmed=True, selection=CHOICE)
    request(ws, ticket, "selection:revoke", **{**fields, **overrides})
    response = receive(ws, ticket)
    assert response["type"] == "browser:selection:revoked"
    return response


def test_only_managed_owner_can_request_revoke(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        hello = frame(ws, "hello")
        assert hello.get("managed_browser_revoke") is True
        ws.send('{"type":"chat:sessions"}')
        chat = frame(ws, "chat:sessions")["active_id"]
        request(ws, "register", "host:register")
        frame(ws, "browser:host:registered")
        assert revoke(ws, chat, 0)["ok"] is False
        with host.ws(f"&view_role=detached_chat&view_chat_id={chat}") as other:
            assert frame(other, "hello")["managed_browser_revoke"] is False
            assert revoke(other, chat, 0)["ok"] is False


@chromium
def test_revoke_checks_live_grant_exact_selection_and_turn_boundary(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        register(ws)
        assert revoke(ws, chat, 0)["ok"] is False
        assert choose(ws, chat, 0)["approved_for_process"]
        for changes in (
            {"confirmed": False}, {"confirmed": 1}, {"allow_next_trace": True},
            {"scope": "default"}, {"expected_revision": False}, {"chat_id": chat + " "},
            {"selection": {"mode": "embedded"}}, {"selection": dict(CHOICE, headed=True)},
        ):
            assert revoke(ws, chat, **changes)["ok"] is False
        with host.ws() as second:
            assert native_session(second) == chat
            assert revoke(second, chat)["ok"] is False
        submit(ws, chat, "busy", "hold")
        start = frame(ws, "start", ticket_id="busy")
        try:
            assert provider.hold.wait(4)
            assert revoke(ws, chat)["error"]["code"] == "session_busy"
        finally:
            provider.release.set()
        frame(ws, "run:settled", run_id=start["run_id"])
        assert state(ws, chat)["approved_for_process"] is True
        assert revoke(ws, chat)["approved_for_process"] is False
        assert revoke(ws, chat)["ok"] is False
        assert choose(ws, chat, 1)["revision"] == 2
        assert revoke(ws, chat)["error"]["code"] == "revision_conflict"
        assert state(ws, chat)["approved_for_process"] is True


@chromium
def test_revoke_closes_only_reviewed_chat_and_keeps_preferences(tmp_path, provider, site):
    url, visits = site
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        register(ws)
        assert choose(ws, chat, 0)["approved_for_process"]
        code = f"page = browser.new_page(url={url!r})\nprint(page.observe().text)"
        assert "local only" in tool(ws, provider, chat, "first", code)
        original = state(ws, chat)["browser_session_id"]
        ws.send('{"type":"chat:session:new","request_id":"second"}')
        other = frame(ws, "chat:session")["navigation"]["effective_id"]
        assert revoke(ws, chat)["ok"] is False
        assert choose(ws, other, 0)["approved_for_process"]
        assert "local only" in tool(ws, provider, other, "other", code)
        assert state(ws, other)["state"] == "ready"
        result = revoke(ws, other)
        assert result["ok"] and result["approved_for_process"] is False
        assert (result["chat_id"], result["scope"], result["revision"], result["selection"]) == (
            other, "chat", 1, CHOICE)
        saved = state(ws, other)
        assert (saved["state"], saved["revision"], saved["selection"]) == (
            "selection_required", 1, CHOICE)
        assert "confirm a browser" in tool(ws, provider, other, "denied", code)
        assert choose(ws, other, 1)["revision"] == 2
        assert state(ws, other)["state"] == "idle"
        assert "released" in tool(ws, provider, other, "stale", """
try:
    page.observe()
except Exception:
    print("released")
else:
    raise AssertionError("stale page")
""")
        ws.send(json.dumps({"type": "chat:session:get", "id": chat}))
        frame(ws, "chat:session")
        assert state(ws, chat)["browser_session_id"] == original
        assert visits == ["", ""]

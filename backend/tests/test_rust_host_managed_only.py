"""A managed-only browser owner cannot serve embedded commands or inherit grants."""

import json
import os
from uuid import uuid4

import pytest

from tests.test_rust_host import BINARY, frame, native_session, provider, running
from tests.test_rust_host_browser_settings import request
from tests.test_rust_host_managed_browser import CHOICE, site, tool

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
chromium = pytest.mark.skipif(
    os.environ.get("VARIANT1_RUST_TEST_BROWSER") != "1", reason="requires pinned headless Chromium",
)
SCHEMA = "variant1.managed-only.v1"


def receive(ws, ticket):
    while True:
        msg = json.loads(ws.recv(timeout=6))
        assert msg["type"] != "browser:host:command", msg
        if msg.get("request_id") == ticket:
            return msg


def register(ws):
    ticket = str(uuid4())
    request(ws, ticket, "host:register-managed", schema=SCHEMA)
    assert receive(ws, ticket) == {
        "type": "browser:host:registered", "request_id": ticket, "available": True,
        "embedded": False, "schema": SCHEMA, "active_runs": [],
    }


def choose(ws, sid, revision, **extra):
    fields = dict(chat_id=sid, scope="chat", expected_revision=revision, confirmed=True,
                  selection=CHOICE)
    ticket = str(uuid4())
    request(ws, ticket, "selection:set", **{**fields, **extra})
    msg = receive(ws, ticket)
    assert msg["type"] == "browser:selection:result"
    return msg


def state(ws, sid):
    ticket = str(uuid4())
    request(ws, ticket, "state:get", chat_id=sid)
    msg = receive(ws, ticket)
    assert (msg["type"], msg["chat_id"]) == ("browser:state", sid)
    return msg


@pytest.mark.parametrize("mode", ["native", "native-trial"])
def test_managed_only_is_distinct_from_an_embedded_command_channel(tmp_path, mode):
    with running(tmp_path, mode=mode) as host, host.ws() as ws:
        hello = frame(ws, "hello")
        assert hello.get("managed_browser_only") is True
        ws.send('{"type":"chat:sessions"}')
        sid = frame(ws, "chat:sessions")["active_id"]
        ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
        frame(ws, "chat:session")
        for fields in ({}, {"schema": 1}, {"schema": SCHEMA, "page_actions": []},
                       {"schema": SCHEMA, "selection_recovery": True}):
            ticket = str(uuid4())
            request(ws, ticket, "host:register-managed", **fields)
            assert receive(ws, ticket)["error"] == "invalid_browser_capabilities"
        for ticket in ("register", "A" + str(uuid4())[1:], " " + str(uuid4())):
            request(ws, ticket, "host:register-managed", schema=SCHEMA)
            assert receive(ws, ticket)["error"] == "invalid_browser_capabilities"
        register(ws)
        register(ws)
        request(ws, "switch", "host:register")
        assert receive(ws, "switch")["error"] == "browser_capabilities_changed"
        request(ws, "get", "settings:get")
        settings = receive(ws, "get")
        assert settings["default"] == {"selection": {"mode": "embedded"}, "revision": 0}
        assert settings["browsers"] == []
        modes = settings["catalog"]["modes"]
        assert modes in ([], ["managed"])
        assert settings["catalog"] == {
            "modes": modes, "managed_only": True, "fields": [],
            "external_confirmation_required": True,
        }
        initial = state(ws, sid)
        assert initial["state"] == "selection_required" and initial["revision"] == 0
        assert initial["selection"] == {"mode": "embedded"}
        assert "approved_for_process" not in initial
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
            assert frame(detached, "hello")["managed_browser_only"] is False
            request(detached, str(uuid4()), "host:register-managed", schema=SCHEMA)
            frame(detached, "error", error="detached_chat_browser_host_forbidden")
        with host.ws() as other:
            assert native_session(other) == sid
            for kind, fields in (("host:register", {}), ("host:register-managed", {"schema": SCHEMA})):
                ticket = str(uuid4())
                request(other, ticket, kind, **fields)
                assert receive(other, ticket)["error"] == "browser_capabilities_changed"
            assert choose(other, sid, 0)["ok"] is False
        assert not (tmp_path / "data/browser/browser-fabric.sqlite3").exists()


def test_managed_only_never_overrides_an_embedded_owner(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        request(ws, "normal", "host:register", selection_recovery=True)
        frame(ws, "browser:host:registered", available=True)
        ticket = str(uuid4())
        request(ws, ticket, "host:register-managed", schema=SCHEMA)
        assert receive(ws, ticket)["error"] == "browser_capabilities_changed"
        request(ws, "get", "settings:get")
        assert "embedded" in receive(ws, "get")["catalog"]["modes"]


@chromium
def test_managed_only_requires_exact_chat_selection_and_rejects_stale_requests(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        register(ws)
        for fields in (
            {"confirmed": 1}, {"confirmed": False}, {"scope": "default", "chat_id": ""},
            {"chat_id": " " + sid}, {"scope": "default"}, {"expected_revision": True},
            {"allow_next_trace": True}, {"selection": {"mode": "embedded"}},
            {"selection": {"mode": "managed"}}, {"selection": dict(CHOICE, headed=True)},
            {"selection": dict(CHOICE, record_sessions=True)},
            {"selection": dict(CHOICE, allow_private_urls=True)},
            {"selection": {"mode": "cdp", "endpoint": "http://127.0.0.1:1"}},
        ):
            assert choose(ws, sid, 0, **fields)["ok"] is False
        assert state(ws, sid)["revision"] == 0
        reply = choose(ws, sid, 0)
        assert reply["ok"] and reply["approved_for_process"] is True
        assert (reply["scope"], reply["chat_id"], reply["selection"], reply["revision"]) == (
            "chat", sid, CHOICE, 1)
        assert choose(ws, sid, 0)["error"]["code"] == "revision_conflict"
        request(ws, "no-capture", "managed:tabs:get", chat_id=sid)
        assert receive(ws, "no-capture")["ok"] is False
        ws.send('{"type":"chat:session:new","request_id":"new"}')
        other = frame(ws, "chat:session")["navigation"]["effective_id"]
        assert choose(ws, sid, 1)["ok"] is False
        assert state(ws, other)["state"] == "selection_required"
        request(ws, "get", "settings:get")
        assert receive(ws, "get")["default"] == {"selection": {"mode": "embedded"}, "revision": 0}


@chromium
def test_managed_only_opens_loopback_after_confirmation_and_drops_grants_on_disconnect(
        tmp_path, provider, site):
    url, visits = site
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            register(ws)
            request(ws, "get", "settings:get")
            assert receive(ws, "get")["catalog"]["modes"] == ["managed"]
            code = f"page = browser.new_page(url={url!r})\nprint(page.observe().text)"
            denied = tool(ws, provider, sid, "without", code)
            assert "confirm a browser" in denied and not visits, denied
            assert choose(ws, sid, 0)["ok"] is True
            assert state(ws, sid)["state"] == "idle" and not visits
            assert "local only" in tool(ws, provider, sid, "approved", code)
            assert state(ws, sid)["state"] == "ready"
            assert visits == [""]
        with host.ws() as ws:
            assert native_session(ws) == sid
            register(ws)
            saved = state(ws, sid)
            assert saved["selection"] == CHOICE and saved["revision"] == 1
            assert saved["state"] == "selection_required" and not saved.get("approved_for_process")
            assert "confirm a browser" in tool(ws, provider, sid, "again", code)
            assert choose(ws, sid, 1)["revision"] == 2
            assert state(ws, sid)["state"] == "idle"
            assert visits == [""]

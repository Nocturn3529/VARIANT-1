"""A desktop registration does not install a managed Chromium runtime."""

import pytest

from tests import test_rust_host as development
from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_browser_settings import request
from tests.test_rust_host_managed_only import choose, chromium, register, state
from tests.test_rust_host_source_worker import source

pytestmark = pytest.mark.skipif(not BINARY, reason="requires a Rust host")


def browser_tool(ws):
    ws.send('{"type":"tools:get","request_id":"availability"}')
    rows = frame(ws, "tools", request_id="availability")["items"]
    return next(row for row in rows if row["name"] == "browser")


@chromium
def test_headless_runtime_availability_does_not_approve_a_selection(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        assert browser_tool(ws)["disabled_reason"] == "no_browser"
        register(ws)
        assert browser_tool(ws)["available"] is True
        assert state(ws, chat)["state"] == "selection_required"
        assert not (tmp_path / "data/browser/browser-fabric.sqlite3").exists()


def test_missing_headless_browser_has_consistent_settings_and_tools(tmp_path, monkeypatch):
    root = source(tmp_path, minimal=True)
    profile = tmp_path / "profile"
    profile.mkdir()
    monkeypatch.setattr(development, "ROOT", root)
    with running(profile, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        register(ws)
        request(ws, "catalog", "settings:get")
        assert frame(ws, "browser:settings", request_id="catalog")["catalog"]["modes"] == []
        assert state(ws, chat)["state"] == "selection_required"
        assert choose(ws, chat, 0)["ok"] is False
        browser = browser_tool(ws)
        assert browser["available"] is False
        assert browser.get("disabled_reason") == "no_browser"
        assert not (profile / "data/browser/browser-fabric.sqlite3").exists()

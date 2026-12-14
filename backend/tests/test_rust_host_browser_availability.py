"""A desktop registration does not install a managed Chromium runtime."""

import os
import shutil

import pytest

from tests import test_rust_host as development
from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_browser_settings import request
from tests.test_rust_host_managed_only import choose, chromium, register, state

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
    root = tmp_path / "source"
    profile = tmp_path / "profile"
    profile.mkdir()
    (root / "config").mkdir(parents=True)
    defaults = "config/llm_config.default.json"
    shutil.copyfile(development.ROOT / defaults, root / defaults)
    python = ".venv/Scripts/python.exe" if os.name == "nt" else ".venv/bin/python"
    for name in ["server.py", "kernel_runtime/worker_main.py", "kernel_runtime/mutation_worker.py", python]:
        target = root / "backend" / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.touch()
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

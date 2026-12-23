"""Opt-in images following browser actions in a synthetic desktop with real workers."""

import json

import pytest

from tests.test_rust_host import (
    BINARY, browser_reply, finish, frame, native_session, provider, register_browser, running, submit,
)
from tests.test_rust_host_elements import BUTTON, FIELD, PRIVATE
from tests.test_rust_host_media import PNG, saved, tab


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def serve(browser, sid, failure):
    page = tab(sid)
    seen = []
    for _ in range(32):
        request = frame(browser, "browser:host:command")
        cmd = request["command"]
        assert cmd["owner_chat_id"] == sid and cmd["run_id"]
        action = cmd["action"]
        if action == "cleanup_run":
            return seen
        if action == "tabs":
            browser_reply(browser, request, tabs=[page])
            continue
        assert cmd["tab_id"] == page["tab_id"]
        assert "include_screenshot" not in cmd and "idempotency_key" not in cmd
        seen.append(action)
        if action == "read":
            entries = [dict(FIELD, value=PRIVATE), BUTTON] if page["document_epoch"] == 12 else []
            browser_reply(browser, request, state=page, text="test", elements=entries)
        elif action == "screenshot":
            assert cmd["document_epoch"] == page["document_epoch"]
            if failure == "refused":
                browser_reply(browser, request, ok=False, error=PRIVATE)
                continue
            row = dict(page)
            if failure == "mixed":
                row["tab_id"] = "url:other"
            elif failure == "changed":
                row["document_epoch"] += 1
            elif failure == "owner":
                row["owner_chat_id"] = "foreign"
            browser_reply(browser, request, image=PNG, image_width=1, image_height=1,
                          target=page, state=row, error=PRIVATE)
        elif action == "navigate":
            page.update(url=cmd["url"], document_epoch=13)
            browser_reply(browser, request, state=page)
        else:
            assert action in {"fill", "click"}
            assert cmd["document_epoch"] == 12
            browser_reply(browser, request, state=page)
    pytest.fail("browser commands did not settle")


def check(tmp_path, provider, code, expected, failure=""):
    provider.tool = lambda prompt: {"category": "explore", "code": code} if prompt == "images" else None
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as browser:
        chat = native_session(ws)
        register_browser(browser)
        submit(ws, chat, "ticket", "images")
        calls = serve(browser, chat, failure)
        finish(ws, chat, "ticket")
        messages = provider.calls[-1]["messages"]
        reply, = (json.loads(m["content"]) for m in messages if m["role"] == "tool")
        assert reply["status"] == "ok", reply["text"]
        assert calls == expected
        assert PRIVATE not in json.dumps(provider.calls)
        assert json.dumps(messages).count(PNG) == (0 if failure else 1)
        assert PNG not in json.dumps(saved(ws, chat))
        submit(ws, chat, "second", "no images")
        finish(ws, chat, "second")
        assert PNG not in json.dumps(provider.calls[-1])
        host.shutdown()
        assert PRIVATE not in host.log.read_text(errors="replace")


@pytest.mark.parametrize("failure", ["refused", "mixed", "changed", "owner"])
def test_unavailable_image_never_replays_or_erases_the_confirmed_effect(tmp_path, provider, failure):
    check(tmp_path, provider, """
read = browser.read()
filled = browser.fill(read.elements[0], "first", include_screenshot=True)
assert filled.ok and filled.action == "fill" and filled.screenshot["status"] == "unavailable"
observed = filled.page.observe(include_screenshot=True)
assert observed.text == "test" and not observed.get("image")
assert observed.screenshot["status"] == "unavailable"
""", ["read", "fill", "screenshot", "read", "screenshot"], failure)


def test_root_and_handle_captures_stay_on_the_confirmed_document(tmp_path, provider):
    check(tmp_path, provider, """
read = browser.read(include_screenshot=True)
assert read.image and read.snapshot["screenshot_artifact_ref"].startswith("artifact://sha256/")
clicked = read.elements[1].click(include_screenshot=True)
assert clicked.screenshot and clicked.ok and clicked.action == "click"
filled = clicked.page.fill(read.elements[0], "page", include_screenshot=True)
assert filled.screenshot and filled.action == "fill"
next_page = browser.navigate("https://fixture.invalid/next", include_screenshot=True)
assert next_page.image and next_page.snapshot["document_epoch"] == 13
assert next_page.page.observe(include_screenshot=False).get("image") is None
""", ["read", "screenshot", "click", "screenshot", "fill", "screenshot",
        "navigate", "read", "screenshot", "read"])

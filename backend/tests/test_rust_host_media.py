"""Model attachment lifetime across the actual Rust listener, worker and scripted provider."""

import json

import pytest

from tests.test_rust_host import (
    BINARY, browser_reply, finish, frame, native_session, provider, register_browser, running, submit,
)


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="


def request(ws, sid, ticket, text="", **extras):
    ws.send(json.dumps({
        "type": "chat", "session_id": sid, "client_id": "media", "text": text,
        "request_id": ticket, "ticket_id": ticket, **extras,
    }))


def saved(ws, sid):
    ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
    return frame(ws, "chat:session")["session"]["messages"]


def tab(sid):
    return {"tab_id": "url:scope-1", "owner_chat_id": sid, "title": "Visible demo",
            "url": "https://fixture.invalid/chat", "active": True, "shown": True, "document_epoch": 12}


def test_model_only_document_and_image_do_not_enter_another_turn(tmp_path, provider):
    token = "model-input-東京-8174"
    files = [{"kind": "text", "name": "demo.txt", "text": token},
             {"kind": "image", "name": "pixel.png", "mime": "image/png", "data": PNG}]
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        request(ws, sid, "invalid", "check", attachments=[{"name": "bad", "text": 4}])
        frame(ws, "chat:rejected", ticket_id="invalid", error="attachment_preparation_failed")
        assert not provider.calls and not saved(ws, sid)
        request(ws, sid, "doc", "describe attached", attachments=files)
        finish(ws, sid, "doc")
        parts = provider.calls[-1]["messages"][-1]["content"]
        assert token in parts[0]["text"]
        assert parts[1]["image_url"]["url"].startswith("data:image/")
        request(ws, sid, "doc", "duplicate", attachments=files)
        frame(ws, "chat:rejected", ticket_id="doc")
        assert len(provider.calls) == 1
        host.shutdown()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        rows = saved(ws, sid)
        assert rows[0]["text"] == "describe attached"
        assert [a["name"] for a in rows[0]["attachments"]] == ["demo.txt", "pixel.png"]
        submit(ws, sid, "followup", "continue")
        finish(ws, sid, "followup")
        payload = json.dumps([rows, provider.calls[-1]], ensure_ascii=False)
        assert "describe attached" in payload and token not in payload and "data:image" not in payload
        host.shutdown()


def test_reference_checks_exact_scoped_tab_without_opening_a_page(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as browser:
        sid = native_session(ws)
        register_browser(browser)
        ref = {"kind": "browser_tab", **tab(sid)}
        for case in ("live", "changed", "other"):
            request(ws, sid, case, references=[ref])
            command = frame(browser, "browser:host:command")
            assert command["command"]["action"] == "tabs"
            assert command["command"]["owner_chat_id"] == sid
            row = tab(sid)
            if case == "changed":
                row["url"] = "https://fixture.invalid/replaced"
            elif case == "other":
                row["owner_chat_id"] = "foreign"
                row["title"] = "not sent to model"
            browser_reply(browser, command, tabs=[row])
            finish(ws, sid, case)
            content = provider.calls[-1]["messages"][-1]["content"]
            assert ("is unavailable" in content) == (case != "live")
            assert "not sent to model" not in content and "replaced" not in content
        assert "is unavailable" not in json.dumps(saved(ws, sid))
        host.shutdown()


@pytest.mark.parametrize("changed", ["", "document", "owner", "width"])
def test_screenshot_is_scoped_to_its_call_and_kept_out_of_chat(tmp_path, provider, changed):
    provider.tool = lambda prompt: {"category": "explore", "code":
        'view=browser.screenshot(tab_id="url:scope-1")\nprint(view.image_width)'} if prompt == "capture" else None
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as browser:
        sid = native_session(ws)
        register_browser(browser)
        submit(ws, sid, "shot", "capture")
        tabs = frame(browser, "browser:host:command")
        assert tabs["command"]["action"] == "tabs"
        browser_reply(browser, tabs, tabs=[tab(sid)])
        receipt = frame(browser, "browser:host:command")
        assert receipt["command"]["action"] == "screenshot"
        assert receipt["command"]["tab_id"] == "url:scope-1"
        row = tab(sid)
        if changed == "document":
            row["document_epoch"] += 1
        if changed == "owner":
            row["owner_chat_id"] = "other"
        browser_reply(browser, receipt, image=PNG, image_width=2 if changed == "width" else 1,
                      image_height=1, media_type="image/png", state=row)
        finish(ws, sid, "shot")
        assert len(provider.calls) == 2
        messages = provider.calls[-1]["messages"]
        tool, = (msg for msg in messages if msg["role"] == "tool")
        assert tool["tool_call_id"] == "test-call" and PNG not in tool["content"]
        assert (json.loads(tool["content"])["status"] == "ok") == (not changed)
        assert json.dumps(messages).count(PNG) == (0 if changed else 1)
        assert PNG not in json.dumps(saved(ws, sid))
        submit(ws, sid, "next", "continue")
        finish(ws, sid, "next")
        assert PNG not in json.dumps(provider.calls[-1])
        host.shutdown()
        assert PNG not in host.log.read_text(errors="replace")

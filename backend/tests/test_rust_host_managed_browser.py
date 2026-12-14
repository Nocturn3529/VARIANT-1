"""Use an isolated managed browser, synthetic provider and loopback-only pages."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from threading import Thread

import pytest

from tests.test_rust_host import BINARY, frame, native_session, provider, running, submit
from tests.test_rust_host_browser_settings import request

pytestmark = pytest.mark.skipif(
    not BINARY or os.environ.get("VARIANT1_RUST_TEST_BROWSER") != "1",
    reason="requires the selected Rust host and a local pinned headless Chromium installation",
)

CHOICE = {"mode": "managed", "headed": False, "record_sessions": False}


@pytest.fixture
def site():
    calls = []

    class Page(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            if self.path != "/fixture":
                return self.send_error(404)
            calls.append(self.headers.get("Cookie", ""))
            text = """<!doctype html><meta charset="utf-8"><title>Owned</title>
                <input aria-label="Fixture"><button onclick="document.querySelector('p').innerText =
                document.querySelector('input').value">Apply</button><p>local only</p>"""
            body = text.encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with ThreadingHTTPServer(("127.0.0.1", 0), Page) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/fixture", calls
        finally:
            server.shutdown()
            thread.join(timeout=2)


def state(ws, sid, ticket):
    request(ws, ticket, "state:get", chat_id=sid)
    return frame(ws, "browser:state", request_id=ticket, chat_id=sid)


def choose(ws, sid, revision, ticket="choose", selection=CHOICE):
    request(ws, ticket, "selection:set", scope="chat", chat_id=sid, selection=selection,
            confirmed=True, expected_revision=revision)
    return frame(ws, "browser:selection:result", request_id=ticket)


def tool(ws, provider, sid, ticket, code):
    provider.tool = {"category": "explore", "code": code}
    before = len(provider.calls)
    submit(ws, sid, ticket, "use the selected managed browser " + ticket)
    event = frame(ws, "start", ticket_id=ticket)
    while True:
        msg = json.loads(ws.recv(timeout=35))
        assert msg["type"] != "browser:host:command", msg
        if msg["type"] == "run:settled" and msg["run_id"] == event["run_id"]:
            break
    assert len(provider.calls) == before + 2
    row = provider.calls[-1]["messages"][-1]
    assert row["role"] == "tool"
    return json.loads(row["content"])["text"]


def test_managed_browser_confirm_release_stale_and_restart(tmp_path, provider, site):
    url, visits = site
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        request(ws, "register", "host:register", selection_recovery=True)
        frame(ws, "browser:host:registered", available=True)
        request(ws, "options", "settings:get")
        assert "managed" in frame(ws, "browser:settings")["catalog"]["modes"]
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
            frame(detached, "hello")
            assert not choose(detached, sid, 0)["ok"]
        assert choose(ws, sid, 0)["selection"] == CHOICE
        initial = state(ws, sid, "idle")
        assert initial["state"] == "idle" and initial["selection"] == CHOICE
        assert initial["revision"] == 1 and not visits
        output = tool(ws, provider, sid, "use", f"""
page = browser.new_page(url={url!r})
assert page.metadata["adapter_kind"] == "managed"
view = page.observe()
assert "local only" in view.text
view.elements[0].fill("東京 Δ")
page.observe().elements[1].click()
print(page.observe().text)
saved_button = page.observe().elements[1]
page.mark(kind="handoff")
""")
        assert "東京 Δ" in output, output
        assert visits == [""]
        current = state(ws, sid, "live")
        assert current["state"] == "ready"
        assert choose(ws, sid, 0, ticket="stale")["error"]["code"] == "revision_conflict"
        assert state(ws, sid, "intact")["browser_session_id"] == current["browser_session_id"]
        assert choose(ws, sid, 1, ticket="change", selection={"mode": "embedded"})["revision"] == 2
        assert choose(ws, sid, 2, ticket="restore")["revision"] == 3
        out = tool(ws, provider, sid, "stale-page", """
for action in (page.observe, saved_button.click):
    try:
        action()
    except Exception:
        print("revoked")
    else:
        raise AssertionError("stale managed handle")
""")
        assert out.count("revoked") == 2, out
        assert state(ws, sid, "released")["state"] == "idle"
        host.shutdown()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        expired = state(ws, sid, "expired")
        assert expired["state"] == "selection_required" and expired["revision"] == 3
        assert expired["selection"] == CHOICE
        assert visits == [""]

"""Qualified actions on a synthetic managed page without requiring a desktop implementation."""

import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread

import pytest

from tests.test_rust_host import frame, native_session, provider, running, submit
from tests.test_rust_host_browser_settings import request
from tests.test_rust_host_managed_browser import CHOICE, choose, pytestmark, tool


@pytest.fixture
def controls_site():
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            if self.path not in ("/first", "/second"):
                return self.send_error(404)
            body = f"""<!DOCTYPE html><meta charset=utf-8><title>Owned</title>
                <h1>{self.path}</h1><select aria-label="Palette" multiple id="palette">
                <option value=r>Red</option><option value=g>Green</option><option value=b>Blue</option>
                <option disabled>Locked</option></select><p id="feedback"></p>
                <script>document.querySelector('select').onchange = event => {{
                    const chosen = [...event.target.selectedOptions].map(o => o.value);
                    document.querySelector('p').innerText = "Selected " + chosen.join("-");
                    document.title = "Changes " + (window.changes = (window.changes || 0) + 1);
                }};</script>""".encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}"
        finally:
            server.shutdown()
            thread.join(timeout=3)


def test_direct_driver_controls_are_scoped_even_if_the_renderer_has_none(tmp_path, provider, controls_site):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        request(ws, "register", "host:register", page_actions=[])
        frame(ws, "browser:host:registered", available=True, page_actions=[])
        assert choose(ws, sid, 0)["selection"] == CHOICE
        output = tool(ws, provider, sid, "actions", f"""
first=browser.navigate({controls_site + '/first'!r})
p=first.page
assert p.metadata["adapter_kind"]=="managed"
assert p.wait("#palette", timeout_ms=0).value["state"]=="visible"
assert p.wait("#missing", state="detached").action=="wait"
for selector in ("[", "#missing"):
    try:
        p.wait(selector, timeout_ms=20)
    except Exception as exc:
        assert exc.receipt["status"]=="failed"
    else:
        raise AssertionError("Unexpected successful wait")
field=first.elements[0]
assert "select" in field.metadata["actions"]
assert field.select("Blue").value==["b"]
observed=p.observe()
assert "Selected b" in observed.text
assert p.select(observed.elements[0],["r","Green"]).value==["r","g"]
assert "Selected r-g" in p.observe().text
p.navigate({controls_site + '/second'!r})
assert "/second" in p.observe().text
assert p.navigate(action="back").navigated
assert "/first" in p.observe().text
assert p.forward().navigated and p.reload().navigated
assert "/second" in p.observe().text
assert not p.forward().navigated
print("controls verified")
""")
        assert output.strip() == "controls verified", output
        host.shutdown()


def test_managed_selection_captures_and_retries_only_the_receipt(tmp_path, provider, controls_site):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        request(ws, "register", "host:register", page_actions=[])
        frame(ws, "browser:host:registered", available=True, page_actions=[])
        assert choose(ws, sid, 0)["selection"] == CHOICE
        provider.tool = {"category": "explore", "code": f"""
view = browser.navigate({controls_site + '/first'!r}, include_screenshot=True)
assert view.image
field = view.elements[0]
changed = field.select("Blue", include_screenshot=True, idempotency_key="select-once")
assert changed.value == ["b"] and changed.screenshot
retry = field.select("Blue", include_screenshot=True, idempotency_key="select-once")
assert retry["replayed"] and retry["operation_id"] == changed.operation_id
assert "screenshot" not in retry and "image" not in retry
ops = view.session.history("operations", operation_id=changed.operation_id)
assert len(ops) == 1 and ops[0]["state"] == "committed"
after = view.page.observe()
assert "Selected b" in after.text and after.title == "Changes 1"
print("selection confirmed")
"""}
        submit(ws, sid, "select", "check the managed selection")
        run = frame(ws, "start", ticket_id="select")
        while True:
            event = json.loads(ws.recv(timeout=35))
            assert event["type"] != "browser:host:command", event
            if event["type"] == "run:settled" and event["run_id"] == run["run_id"]:
                break
        tool_message, = (m for m in provider.calls[-1]["messages"] if m["role"] == "tool")
        reply = json.loads(tool_message["content"])
        assert reply["text"].strip() == "selection confirmed", reply
        host.shutdown()

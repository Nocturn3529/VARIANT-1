"""Qualified actions on a synthetic managed page without requiring a desktop implementation."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread

import pytest

from tests.test_rust_host import frame, native_session, provider, running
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

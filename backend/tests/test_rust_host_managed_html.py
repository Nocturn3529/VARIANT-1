"""Managed HTML observations with disposable pages and a synthetic model."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import Thread

import pytest

from tests.test_rust_host import BINARY, frame, native_session, provider, running
from tests.test_rust_host_browser_aliases import run_cell
from tests.test_rust_host_browser_settings import request
from tests.test_rust_host_managed_browser import (
    CHOICE, choose, pytestmark as managed_only, state, tool,
)


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
PRIVATE = "hidden-fixture-39d1"


@pytest.fixture
def pages():
    visits = []

    class Page(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            if self.path == "/deep":
                body = "<div>" * 70 + "Nested" + "</div>" * 70
            elif self.path in ("/first", "/second"):
                body = f"""<main role="main" data-session="{PRIVATE}">
                    <h1>Inventory 🌱</h1><p>Parcel &amp; Label</p>
                    <table><tr><td role="cell" colspan="2">Item</td></tr></table>
                    <a href="/path?token={PRIVATE}" onclick="alert('{PRIVATE}')">Details</a>
                    <form hidden><input type="password" value="{PRIVATE}"></form>
                    <input type="hidden" value="{PRIVATE}">
                    <script>let fixture='{PRIVATE}'</script><!-- {PRIVATE} -->
                    <span style="display:none">{PRIVATE}</span></main>"""
            else:
                return self.send_error(404)
            visits.append(self.path)
            payload = ("<!doctype html><meta charset=utf-8><title>Inventory</title>" + body).encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(payload)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(payload)

    with ThreadingHTTPServer(("127.0.0.1", 0), Page) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}", visits
        finally:
            server.shutdown()
            thread.join(timeout=2)


def test_embedded_page_never_offers_or_dispatches_html(tmp_path, provider):
    output, commands, _ = run_cell(tmp_path, provider, """
import inspect
page = next(p for p in browser.tabs()["items"] if p.id == "url:scope:1")
assert "include_html" not in inspect.signature(page.navigate).parameters
params = inspect.signature(page.observe).parameters
assert list(params)[2:4] == ["include_html", "include_screenshot"]
assert params["include_html"].annotation == "Literal[False]"
assert params["include_html"].default is False
for operation in (
    lambda: browser.read(target_id=page, include_html=True),
    lambda: browser.navigate("about:blank", target_id=page, include_html=True),
    lambda: page.observe(include_html=True),
    lambda: page.observe(1200, 20, True),
    lambda: page.observe(1200, 20, True, True),
    lambda: page.navigate(url="about:blank", include_html=True),
):
    try:
        operation()
    except Exception:
        continue
    raise AssertionError("Unsupported HTML succeeded")
assert browser.read(target_id=page, include_html=False).get("html") is None
print("verified")
""")
    assert output == "verified"
    assert [cmd["action"] for cmd in commands] == ["read"]
    assert "include_html" not in commands[0]


@managed_only
def test_managed_html_is_opt_in_sanitized_bound_and_never_replays(tmp_path, provider, pages):
    site, visits = pages
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        request(ws, "register", "host:register", selection_recovery=True)
        frame(ws, "browser:host:registered", available=True)
        assert choose(ws, sid, 0)["selection"] == CHOICE
        output = tool(ws, provider, sid, "html", f"""
import hashlib, inspect
first = browser.navigate({site + '/first'!r}, kind="managed", include_html=True)
page = first.page
params = inspect.signature(page.navigate).parameters
assert list(params)[-3:] == ["include_screenshot", "idempotency_key", "include_html"]
assert params["include_html"].default is False
params = inspect.signature(page.observe).parameters
assert list(params) == ["max_chars", "max_elements", "include_html", "include_screenshot", "idempotency_key"]
assert params["include_html"].annotation == "bool" and params["include_html"].default is False
assert page.observe().get("html") is None
assert browser.read(include_html=False).get("html_ref") is None
limited = browser.read(target_id=page, session_id=first.session.id,
                       max_chars=9, max_elements=0, include_html=True)
assert limited.elements == [] and "Parcel" not in limited.html
again = page.observe(include_html=True, max_elements=0)
for bad in (
    lambda: browser.navigate({site + '/second'!r}, include_html=1),
    lambda: page.navigate(action="reload", include_html=True),
    lambda: page.observe(include_html="true"),
):
    try:
        bad()
    except Exception:
        continue
    raise AssertionError("Invalid HTML option was accepted")
second = page.navigate(url={site + '/second'!r}, include_html=True)
assert second.snapshot["document_epoch"] != first.snapshot["document_epoch"]
for doc in (first, again, second):
    assert doc.html_sanitized and not doc.html_truncated
    assert doc.snapshot["html_sanitized"] and doc.target_id == page.id
    assert doc.snapshot["artifacts"]["html"] == doc.html_ref
    assert doc.html_ref == "artifact://sha256/" + hashlib.sha256(doc.html.encode()).hexdigest()
    assert doc.get("html_structure") is None
    assert "Inventory 🌱" in doc.html and "Parcel &amp; Label" in doc.html
    assert '<td role="cell" colspan="2">' in doc.html
    assert not any(x in doc.html for x in ("href=", "onclick", "<input", "<form",
                                          "<script", "data-session", "<!--", "hidden-fixture"))
deep = page.navigate(url={site + '/deep'!r}, include_html=True)
assert deep.html_status == "too_large" and deep.html_truncated
assert deep.html == "" and deep.html_ref is None
assert deep.snapshot["artifacts"]["html"] is None
page.mark(kind="handoff")
print("verified")
""")
        assert output.strip() == "verified", output
        assert visits == ["/first", "/second", "/deep"]
        assert choose(ws, sid, 1, ticket="release", selection={"mode": "embedded"})["revision"] == 2
        assert choose(ws, sid, 2, ticket="renew")["revision"] == 3
        output = tool(ws, provider, sid, "stale", """
try:
    page.observe(include_html=True)
except Exception:
    print("revoked")
else:
    raise AssertionError("Old page handle survived selection change")
""")
        assert output.strip() == "revoked", output
        assert state(ws, sid, "after")["state"] == "idle"
        assert visits == ["/first", "/second", "/deep"]
        assert PRIVATE not in json.dumps(provider.calls)
        host.shutdown()
        assert PRIVATE not in host.log.read_text(errors="replace")

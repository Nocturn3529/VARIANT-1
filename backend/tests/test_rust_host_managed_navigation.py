"""Exercise navigation and scoped references through Chromium and the real worker."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import Thread

import pytest

from tests.test_rust_host import finish, frame, native_session, provider, running
from tests.test_rust_host_browser_settings import request
from tests.test_rust_host_managed_browser import CHOICE, choose, pytestmark, state, tool
from tests.test_rust_host_media import request as mention


@pytest.fixture
def pages():
    calls = []

    class Page(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            if self.path == "/start":
                text = """<title>Start</title><a href="/arrived">Next</a>
                           <form action="/arrived"><input aria-label="Continue"></form>"""
            elif self.path in ("/arrived", "/arrived?"):
                text = "<title>Arrived</title><p>Exact destination</p>"
            else:
                return self.send_error(404)
            calls.append(self.path.rstrip("?"))
            body = ("<!doctype html>" + text).encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with ThreadingHTTPServer(("127.0.0.1", 0), Page) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}", calls
        finally:
            server.shutdown()
            thread.join(timeout=2)


@pytest.mark.parametrize("action", ["click", "keys"])
def test_managed_navigation_keeps_exact_reference_without_reopening(tmp_path, provider, pages, action):
    site, visits = pages
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        request(ws, "register", "host:register", selection_recovery=True)
        frame(ws, "browser:host:registered", available=True)
        assert choose(ws, sid, 0)["selection"] == CHOICE
        reply = tool(ws, provider, sid, "follow", f"""
import json
page = browser.new_page(url={site + '/start'!r})
view = page.observe()
before = view.page.metadata["document_epoch"]
action = {action!r}
moved = view.elements[0].click() if action == "click" else view.elements[1].keys("Enter")
assert moved.navigated and moved.target_id == page.id
after = moved.page.metadata["document_epoch"]
assert before != after
try:
    view.elements[0].click()
except Exception:
    pass
else:
    raise AssertionError("old element remained available")
visible = browser.read()
assert "Exact destination" in visible.text
print(json.dumps(dict(tab_id=page.id, url=visible.url, document_epoch=after)))
""")
        assert "document_epoch" in reply, reply
        ref = dict(json.loads(reply), kind="browser_tab", title="Arrived", owner_chat_id=sid)
        assert ref["url"].rstrip("?") == site + "/arrived"
        session = state(ws, sid, "ready")["browser_session_id"]
        assert session and visits == ["/start", "/arrived"]
        provider.tool = None
        for ticket, title in (("live", "Arrived"), ("changed", "Start")):
            mention(ws, sid, ticket, references=[dict(ref, title=title)])
            finish(ws, sid, ticket)
            note = provider.calls[-1]["messages"][-1]["content"]
            assert ref["tab_id"] in note
            assert ("is unavailable" in note) == (ticket == "changed")
        text = tool(ws, provider, sid, "continued", """
again = browser.read()
assert again.target_id == page.id
print(again.text)
""")
        assert "Exact destination" in text, text
        assert state(ws, sid, "after")["browser_session_id"] == session
        assert visits == ["/start", "/arrived"]
        host.shutdown()

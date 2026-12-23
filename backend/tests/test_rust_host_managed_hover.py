"""Verify managed hover through the native host and a disposable CPython session."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import Thread

import pytest

from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit
from tests.test_rust_host_browser_aliases import run_cell
from tests.test_rust_host_browser_settings import request
from tests.test_rust_host_managed_browser import CHOICE, choose, pytestmark as managed_only


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


@pytest.fixture
def hover_site():
    visits = []
    html = """<!doctype html><meta charset=utf-8><title>Pointer fixture</title>
    <link rel=icon href="data:,">
    <style>
      main {margin: TOPpx 0 0 60px}
      button {width: 130px; height: 42px}
      span {display: none}
      #left:hover ~ #tip-left, #right:hover ~ #tip-right {display: block}
    </style>
    <main>
      <button id=left>Left</button><button id=right>Right</button>
      <button disabled>Disabled</button>
      <span id=tip-left>Left tooltip</span><span id=tip-right>Right tooltip</span>
      <p id=status></p>
    </main>
    <script>
      const entered = [];
      let writes = 0;
      function report() {
        document.querySelector('#status').textContent =
          'Entered [' + entered.join(',') + '] writes ' + writes;
      }
      for (const b of document.querySelectorAll('button')) {
        b.addEventListener('pointerenter', event => {
          entered.push(event.isTrusted ? b.id : 'synthetic');
          report();
        });
      }
      for (const event of ['pointerdown', 'click', 'keydown', 'input']) {
        document.addEventListener(event, () => { ++writes; report(); }, true);
      }
      report();
    </script>"""

    class Page(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            visits.append(("GET", self.path))
            if self.path not in ("/controls", "/other", "/after"):
                return self.send_error(404)
            payload = html.replace("TOPpx", "80px" if self.path == "/controls" else "280px").encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(payload)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(payload)

        def do_POST(self):
            visits.append(("POST", self.path))
            self.send_error(405)

    with ThreadingHTTPServer(("127.0.0.1", 0), Page) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}", visits
        finally:
            server.shutdown()
            thread.join(timeout=2)


def test_embedded_hover_is_unavailable_without_adapter_dispatch(tmp_path, provider):
    output, commands, _ = run_cell(tmp_path, provider, """
view = browser.read(target_id="url:scope:1")
for element in view.elements:
    assert "hover" not in element.metadata["actions"]
    assert "hover" not in element.describe()["method_signatures"]
    assert not hasattr(element, "hover")
print("verified")
""")
    assert output == "verified"
    assert [cmd["action"] for cmd in commands] == ["read"]


@managed_only
def test_managed_hover_is_real_scoped_and_replayed_only_as_a_receipt(tmp_path, provider, hover_site):
    site, visits = hover_site
    code = f"""
from dataclasses import replace

def rejected(action):
    try:
        action()
    except Exception:
        return
    raise AssertionError("Unsafe hover was accepted")

page = browser.new_page(url={site + '/controls'!r})
initial = page.observe()
left, right, disabled = initial.elements
assert "Entered [] writes 0" in initial.text
assert "hover" in left.metadata["actions"]
assert "hover" not in disabled.metadata["actions"] and not hasattr(disabled, "hover")

first = left.hover(idempotency_key="hover-left", include_screenshot=True)
assert first.ok and first.action == "hover" and first.target_id == page.id
assert first.screenshot.metadata["media_type"] == "image/png"
assert first.screenshot.metadata["scope"] == initial.owner_chat_id
second = right.hover(idempotency_key="hover-right")
assert second.ok and second.operation_id != first.operation_id
retry = left.hover(idempotency_key="hover-left", include_screenshot=True)
assert retry["replayed"] and retry["operation_id"] == first.operation_id
assert retry.get("screenshot") is None
rejected(lambda: right.hover(idempotency_key="hover-left", include_screenshot=True))

fresh = page.observe()
assert "Entered [left,right] writes 0" in fresh.text, fresh.text
assert "Right tooltip" in fresh.text and "Left tooltip" not in fresh.text
records = [r for r in initial.session.history("operations") if r["kind"] == "hover"]
assert [r["operation_id"] for r in records] == [second.operation_id, first.operation_id]
for record in records:
    assert record["state"] == "committed" and record["target_id"] == page.id
    assert record["before"]["document_epoch"] == initial.snapshot["document_epoch"]
    assert record["before"]["observation_revision"] == left.revision

rejected(left.hover)
current = fresh.elements[0]
rejected(replace(current, generation=current.generation + 1).hover)
other = browser.new_page(url={site + '/other'!r})
foreign = replace(current, id=other.id + ":" + current.metadata["backend_ref"])
rejected(foreign.hover)
assert "Entered [] writes 0" in other.observe().text
assert "Entered [left,right] writes 0" in page.observe().text
old = page.observe().elements[0]
page.navigate(url={site + '/after'!r})
rejected(old.hover)
after = page.observe()
assert after.snapshot["document_epoch"] != initial.snapshot["document_epoch"]
assert "Entered [] writes 0" in after.text
print("verified")
"""
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        request(ws, "register", "host:register", selection_recovery=True)
        frame(ws, "browser:host:registered", available=True)
        assert choose(ws, sid, 0)["selection"] == CHOICE
        provider.tool = lambda prompt: {"category": "explore", "code": code} if prompt == "hover" else None
        submit(ws, sid, "pointer", "hover")
        finish(ws, sid, "pointer")
        messages = provider.calls[-1]["messages"]
        reply, = (json.loads(row["content"]) for row in messages if row["role"] == "tool")
        assert reply["status"] == "ok" and reply["text"].strip() == "verified", reply["text"]
        assert json.dumps(messages).count("data:image/png;base64,") == 1
        assert visits == [("GET", "/controls"), ("GET", "/other"), ("GET", "/after")]
        host.shutdown()

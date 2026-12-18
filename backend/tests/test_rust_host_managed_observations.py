"""Synthetic managed pages exercise per-tab data and outcome fencing."""

import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread

import pytest

from tests.test_rust_host import finish, frame, native_session, provider, running, submit
from tests.test_rust_host_browser_settings import request
from tests.test_rust_host_managed_browser import CHOICE, choose, pytestmark


@pytest.fixture
def forms():
    docs = {
        "/block": """
            <div style="position:relative;width:280px">
              <button onclick="log.textContent='dispatched'">Blocked</button>
              <div id="cover" style="position:absolute;inset:0"></div>
            </div>
            <button onclick="cover.remove()">Uncover</button>
            <p id="log">waiting</p>""",
        "/draft": """
            <input aria-label="Draft" oninput="preview.textContent=this.value">
            <p id="preview">Empty</p>""",
        "/controls": """
            <label>Box<input type="checkbox" checked></label>
            <label>One<input type="radio" name="r" checked></label>
            <label>Two<input type="radio" name="r"></label>
            <label>Readonly<input type="checkbox" disabled></label>
            <button role="tab" aria-selected="true">Active</button>
            <button role="tab" aria-selected="invalid">Unknown</button>
            <input type="password" aria-label="Code" value="private-placeholder">
            <script>
              for(let i=0;i<300;i++) {
                const b=document.createElement('button');
                b.textContent='Action '+i;
                document.body.appendChild(b);
              }
            </script>""",
    }
    visits = []

    class Form(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            if self.path not in docs:
                return self.send_error(404)
            visits.append(self.path)
            data = ('<!doctype html><meta charset=utf-8><link rel=icon href="data:,">'
                    + docs[self.path]).encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with ThreadingHTTPServer(("127.0.0.1", 0), Form) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}", visits
        finally:
            server.shutdown()
            thread.join(timeout=2)


def execute(tmp_path, provider, url, code):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        request(ws, "register", "host:register", selection_recovery=True)
        frame(ws, "browser:host:registered", available=True)
        assert choose(ws, sid, 0)["selection"] == CHOICE
        provider.tool = {"category": "explore", "code": "site=" + repr(url) + "\n" + code}
        submit(ws, sid, "observe", "observe")
        finish(ws, sid, "observe")
        messages = provider.calls[-1]["messages"]
        assert "private-placeholder" not in json.dumps(messages)
        reply, = (json.loads(row["content"]) for row in messages if row["role"] == "tool")
        assert reply["status"] == "ok" and reply["text"].strip() == "verified", reply["text"]
        host.shutdown()


def test_obstructed_click_does_not_replay_or_discard_another_tabs_draft(tmp_path, provider, forms):
    site, visits = forms
    execute(tmp_path, provider, site, """
draft = browser.new_page(url=site + '/draft')
draft.observe().elements[0].fill('unsaved changes')
page = browser.new_page(url=site + '/block')
before = page.observe()
target = before.elements[0]

def uncertain():
    try:
        target.click(idempotency_key='single-click')
    except Exception as exc:
        assert exc.receipt['status'] == 'unknown_effect', exc.receipt
    else:
        raise AssertionError('click should not be confirmed')

uncertain()
assert 'unsaved changes' in draft.observe().text
try:
    before.elements[1].click()
except Exception:
    pass
else:
    raise AssertionError('stale observation was accepted')
current = page.observe()
assert current.snapshot['document_epoch'] == before.snapshot['document_epoch']
assert 'waiting' in current.text
current.elements[1].click()
uncertain()
assert 'waiting' in page.observe().text
assert 'unsaved changes' in draft.observe().text
print('verified')
""")
    assert visits == ["/draft", "/block"]


def test_form_observations_show_state_and_honor_element_limits(tmp_path, provider, forms):
    site, visits = forms
    execute(tmp_path, provider, site, """
page = browser.new_page(url=site + '/controls')
prior = page.observe()
assert len(prior.elements) == 307, len(prior.elements)
assert prior.elements[-1].metadata['name'] == 'Action 299'
for index,expected in enumerate([True,True,False,False]):
    assert prior.elements[index].metadata['checked'] is expected
    assert prior.snapshot['elements'][index]['checked'] is expected
assert prior.elements[3].metadata['disabled']
assert prior.elements[4].metadata['selected'] is True
assert prior.elements[5].metadata.get('selected') is None
assert ('private-' + 'placeholder') not in str(prior.snapshot)
assert ('private-' + 'placeholder') not in str(prior.elements[6].metadata)
prior.elements[2].click()
after = page.observe(max_elements=3)
assert len(after.elements) == 3
assert after.elements[1].metadata['checked'] is False and after.elements[2].metadata['checked'] is True
assert prior.elements[1].metadata['checked'] is True
assert not page.observe(max_elements=0).elements
print('verified')
""")
    assert visits == ["/controls"]

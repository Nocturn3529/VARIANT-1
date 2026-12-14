"""Local waits use an owned main frame and never initiate navigation."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread

import pytest

from tests.test_rust_host import provider
from tests.test_rust_host_managed_observations import execute, pytestmark


@pytest.fixture
def transitions():
    events = []
    pages = {
        "/start": """
         <button onclick="setTimeout(() => history.pushState({}, '', '/step'), 250)">Step</button>
         <button onclick="setTimeout(() => location.href='/finish', 250)">Done</button>
         <iframe src="/frame"></iframe>
        """,
        "/finish": "<p id='ready'>Finished</p>",
        "/frame": "<p>Child</p>",
        "/other": "<p>Other page</p>",
        "/replace": """
          <button id="original" disabled>Original</button>
          <button id="stay">Stay</button>
          <button onclick="switchNodes()">Change</button>
          <script>
            function switchNodes(){
                const old = document.querySelector('#original');
                const next = old.cloneNode(true);
                next.textContent = 'Replacement';
                old.replaceWith(next);
                document.querySelector('#stay').style.visibility = 'hidden';
            }
          </script>
        """,
    }

    class Page(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            if self.path not in pages:
                return self.send_error(404)
            events.append(self.path)
            data = ('<!doctype html><meta charset=utf-8><link rel=icon href="data:,">'
                    + pages[self.path]).encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with ThreadingHTTPServer(("127.0.0.1", 0), Page) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}", events
        finally:
            server.shutdown()
            thread.join(timeout=2)


def test_waits_for_the_exact_owned_url_and_load_state_in_the_background(tmp_path, provider, transitions):
    site, events = transitions
    execute(tmp_path, provider, site, """
page = browser.new_page(url=site + '/start')
other = browser.new_page(url=site + '/other')
assert page.wait(condition='load_state').value == {'condition':'load_state','state':'domcontentloaded'}
assert page.wait(condition='load_state',state='load').value['state'] == 'load'
assert page.wait('button',state='attached').value == {'condition':'element','state':'attached'}
assert page.wait(condition='element',selector='button').value['state'] == 'visible'
before = page.observe()
before.elements[0].click()
step = page.wait(condition='url',url=site+'/step')
assert step.value == {'condition':'url','url':site+'/step'}
assert step.target['document_epoch'] != before.snapshot['document_epoch']
try:
    before.elements[1].click()
except Exception:
    pass
else:
    raise AssertionError('old handle survived the transition')
page.observe().elements[1].click()
end = page.wait(condition='url', url=site+'/finish')
assert end.value['url'] == site+'/finish' and end.target['document_epoch'] != step.target['document_epoch']
assert page.wait(condition='load_state',state='networkidle').value['state'] == 'networkidle'
assert page.wait('#ready').value['state'] == 'visible'
assert 'Other page' in other.observe().text
assert 'Finished' in page.observe().text
print('verified')
""")
    assert sorted(events) == ["/finish", "/frame", "/other", "/start"]


def test_deadlines_ignore_unrelated_tabs_and_child_frames_and_reject_mixed_waits(tmp_path, provider, transitions):
    site, events = transitions
    execute(tmp_path, provider, site, """
import time
page = browser.new_page(url=site + '/start')
other = browser.new_page(url=site + '/other')
t = time.monotonic()
assert page.wait(timeout_ms=80).value == {'condition':'timeout','elapsed_ms':80}
assert time.monotonic() - t >= 0.075
assert page.wait(condition='timeout',timeout_ms=0).value['elapsed_ms'] == 0
for path in ('/frame', '/other', '/missing', '/start?wrong'):
    try:
        page.wait(condition='url',url=site+path,timeout_ms=60)
    except Exception as error:
        assert error.receipt['status'] == 'failed', error.receipt
    else:
        raise AssertionError(path)
for args in [
    dict(condition='url'), dict(condition='url',url='file:///sample'),
    dict(condition='url',url='http://u@127.0.0.1/'),
    dict(condition='url',url=site+'/start',state='load'),
    dict(condition='timeout',selector='button'), dict(condition='load_state',state='visible'),
    dict(condition='load_state',selector='button'), dict(condition='none'),
    dict(condition='element'), dict(selector=''), dict(state='hidden'),
    dict(url=site+'/start'),dict(condition='timeout',timeout_ms=True)
]:
    try:
        page.wait(**args)
    except Exception:
        pass
    else:
        raise AssertionError(args)
assert page.wait(condition='url',url=site+'/start',timeout_ms=0).value['url'] == site+'/start'
assert page.wait('button',timeout_ms=0).value['state'] == 'visible'
assert 'Other page' in other.observe().text
print('verified')
""")
    assert sorted(events) == ["/frame", "/other", "/start"]


def test_reference_wait_keeps_the_observed_node_when_a_selector_finds_a_replacement(tmp_path, provider, transitions):
    site, events = transitions
    execute(tmp_path, provider, site, """
page = browser.new_page(url=site+'/replace')
view = page.observe()
assert 'backend_ref' in str(page.describe()['method_signatures']['wait'])
old, stay, change = view.elements
ref = old.metadata['backend_ref']
assert old.metadata['disabled'] and not old.metadata['actions']
assert page.wait(backend_ref=ref,timeout_ms=0).value == {'condition':'element','state':'visible'}
assert page.wait(backend_ref=ref,state='attached').value['state'] == 'attached'
change.click()
assert page.wait(backend_ref=ref,state='detached').value['state'] == 'detached'
assert page.wait(backend_ref=ref,state='hidden',timeout_ms=0).value['state'] == 'hidden'
assert page.wait('#original',timeout_ms=0).value['state'] == 'visible'
assert page.wait(condition='element',backend_ref=stay.metadata['backend_ref'],state='hidden').value['state'] == 'hidden'
assert page.wait(backend_ref=stay.metadata['backend_ref'],state='attached').value['state'] == 'attached'
for stale, wanted in [(ref,'visible'),(ref,'attached'),(stay.metadata['backend_ref'],'detached')]:
    try:
        page.wait(backend_ref=stale, state=wanted, timeout_ms=40)
    except Exception as error:
        assert error.receipt['status'] == 'failed', error.receipt
    else:
        raise AssertionError(wanted)
assert page.observe().elements[0].metadata['name'] == 'Replacement'
print('verified')
""")
    assert events == ["/replace"]


def test_reference_wait_rejects_changed_observations_and_other_pages(tmp_path, provider, transitions):
    site, events = transitions
    execute(tmp_path, provider, site, """
page = browser.new_page(url=site+'/replace')
other = browser.new_page(url=site+'/replace')
prior = page.observe().elements[0].metadata['backend_ref']
ref = page.observe().elements[0].metadata['backend_ref']
foreign = other.observe().elements[0].metadata['backend_ref']
def denied(**args):
    try:
        page.wait(timeout_ms=0, **args)
    except Exception:
        return
    raise AssertionError(args)
for invalid in ['',False,123,foreign,prior,ref+'9','foreign:'+ref,ref+' ']:
    denied(backend_ref=invalid,state='detached')
denied(backend_ref=ref,selector='button')
denied(backend_ref=ref,condition='timeout')
denied(backend_ref=ref,condition='load_state')
denied(backend_ref=ref,condition='url',url=site+'/replace')
assert page.wait(backend_ref=ref).value['state'] == 'visible'
assert other.wait(backend_ref=foreign).value['state'] == 'visible'
assert browser.tabs()['current'].id == other.id
page.set_viewport(777,456)
denied(backend_ref=ref,state='detached')
fresh = page.observe().elements[0].metadata['backend_ref']
page.reload()
denied(backend_ref=fresh,state='hidden')
assert page.wait(backend_ref=page.observe().elements[0].metadata['backend_ref']).value['state'] == 'visible'
print('verified')
""")
    assert events == ["/replace"] * 3

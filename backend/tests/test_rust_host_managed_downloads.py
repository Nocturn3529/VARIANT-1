"""Download attribution uses only disposable loopback servers and owned pages."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import Thread

import pytest

from tests.test_rust_host import frame, native_session, provider, running
from tests.test_rust_host_browser_history import JOURNAL
from tests.test_rust_host_browser_settings import register
from tests.test_rust_host_managed_browser import choose, pytestmark, tool


@pytest.fixture
def reports():
    calls = []

    class Page(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            if self.path == "/page":
                data = (b'<!doctype html><meta charset=utf-8><title>Fixture</title>'
                        b'<link rel=icon href="data:,"><p>previous-contents</p>'
                        b'<a download href="/file?private-marker">Get file</a>')
                content_type = "text/html"
            elif self.path == "/background":
                data = (b'<!doctype html><link rel=icon href="data:,"><title>Local</title>'
                        b'<a download href="/empty" id="late">Delayed</a><script>'
                        b'setTimeout(()=>{document.querySelector("#late").click();'
                        b'document.body.id="attempted"},300)</script>')
                content_type = "text/html"
            elif self.path in ("/file?private-marker", "/empty"):
                data = b"\x00test-file-only\xff" if self.path != "/empty" else b""
                content_type = "application/octet-stream"
            else:
                return self.send_error(404)
            calls.append(self.path)
            self.send_response(200)
            if content_type == "application/octet-stream":
                self.send_header("Content-Disposition", 'attachment; filename="report.bin"')
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with ThreadingHTTPServer(("127.0.0.1", 0), Page) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}", calls
        finally:
            server.shutdown()
            thread.join(timeout=2)


def test_download_belongs_to_the_original_action_and_chat(tmp_path, provider, reports):
    url, calls = reports
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        register(ws)
        assert choose(ws, chat, 0)["ok"]
        output = tool(ws, provider, chat, "take", f"""
import hashlib
page = browser.new_page(url={url + '/page'!r})
before = page.observe()
browser_session = before.session
assert not browser_session.history('downloads')
entry = before.elements[0]
response = browser.click(entry, idempotency_key='download-one')
assert response.download_state == 'completed', response.download_state
ref = response.operation_id
row = response.download
assert row['operation_id'] == ref and row['target_id'] == page.id
assert row['scope']['chat_id'] == {chat!r}
assert row['suggested_filename'] == 'report.bin'
payload = b'\\x00test-file-only\\xff'
assert row['sha256'] == hashlib.sha256(payload).hexdigest()
assert row['artifact'].read_bytes() == payload
assert row['artifact'].ref == row['artifact_ref']
assert row['download_id'] == response.downloads[0]['download_id']
retry = browser.click(entry, idempotency_key='download-one')
assert retry['replayed'] and retry['download']['download_id'] == row['download_id']
assert retry['download']['artifact'].read_bytes() == payload
print(ref)
""")
        assert output.strip().startswith("browserop_"), output
        again = tool(ws, provider, chat, "history", """
assert 'previous-contents' in page.observe().text
records = browser_session.history('downloads',operation_id=ref)
assert len(records)==1 and records[0]['download_id']==row['download_id']
assert records[0]['artifact'].read_bytes()==payload
assert not browser_session.history('downloads',operation_id=before.operation_id)
print('verified')
""")
        assert "verified" in again, again
        ws.send(json.dumps({"type": "chat:session:new", "request_id": "other"}))
        other = frame(ws, "chat:session")["session"]["id"]
        assert other != chat and choose(ws, other, 0)["ok"]
        check = tool(ws, provider, other, "next", f"""
second = browser.new_page(url={url + '/page'!r})
assert not second.observe().session.history('downloads',operation_id={output.strip()!r})
print('isolated')
""")
        assert "isolated" in check, check
        assert calls == ["/page", "/file?private-marker", "/page"]
        host.shutdown()
    for path in (tmp_path / JOURNAL).parent.glob("journal.sqlite3*"):
        for marker in (b"report.bin", b"private-marker", b"test-file-only", b"download-one"):
            assert marker not in path.read_bytes()


def test_attachment_response_does_not_project_a_previous_page(tmp_path, provider, reports):
    url, calls = reports
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        register(ws)
        assert choose(ws, chat, 0)["ok"]
        output = tool(ws, provider, chat, "direct", f"""
initial = browser.navigate({url + '/page'!r})
result = browser.navigate({url + '/empty'!r}, include_screenshot=True, include_html=True)
assert result.document_state == 'attachment'
assert result.observation_status == 'unavailable'
assert not result.text and not result.elements and not result.get('image') and not result.get('html')
assert result.download_state == 'completed' and result.download['bytes'] == 0
assert result.download['artifact'].read_bytes() == b''
assert result.session.history("downloads")[0]["operation_id"] == result.operation_id
print('empty-received')
""")
        assert "empty-received" in output, output
        assert calls == ["/page", "/empty"]
        host.shutdown()


def test_new_tab_attachment_stays_on_its_own_page(tmp_path, provider, reports):
    url, calls = reports
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        register(ws)
        assert choose(ws, chat, 0)["ok"]
        output = tool(ws, provider, chat, "filetab", f"""
page = browser.new_page(url={url + '/file?private-marker'!r})
assert page.metadata['download_state'] == 'completed'
observed = page.observe()
assert observed.document_state == "attachment" and not observed.text
saved = observed.download
assert saved['operation_id'] == observed.download_operation_id == page.metadata['operation_id']
assert saved['artifact'].read_bytes() == b'\\x00test-file-only\\xff'
other = browser.new_page(url={url + '/page'!r})
ordered = other.observe().session.history('downloads', operation_id=saved['operation_id'])
assert ordered[0]['target_id']==page.id and other.id != page.id
print('filetab-received')
""")
        assert "filetab-received" in output, output
        assert calls == ["/file?private-marker", "/page"]
        host.shutdown()


def test_unsolicited_file_is_not_attached_to_a_later_key_action(tmp_path, provider, reports):
    url, calls = reports
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        register(ws)
        assert choose(ws, chat, 0)["ok"]
        output = tool(ws, provider, chat, "other-page", f"""
background = browser.new_page(url={url + '/background'!r})
assert background.wait('#attempted').value['state'] == 'visible'
assert not background.observe().session.history('downloads')
explicit = browser.new_page(url={url + '/page'!r})
response = explicit.observe().elements[0].keys('Enter')
rows = explicit.observe().session.history('downloads')
assert len(rows) == 1 and rows[0]['operation_id'] == response.operation_id
assert response.download['target_id'] == explicit.id
assert response.download['artifact'].read_bytes() == b'\\x00test-file-only\\xff'
print('only-requested')
""")
        assert "only-requested" in output, output
        assert calls == ["/background", "/empty", "/page", "/file?private-marker"]
        host.shutdown()

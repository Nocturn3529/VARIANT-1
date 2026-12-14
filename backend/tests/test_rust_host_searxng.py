"""Search lifecycle controls using only private profiles and a loopback responder."""

import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread

import pytest

from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_web import command, tools

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


@pytest.fixture
def endpoint(tmp_path):
    requests = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            requests.append((self.path, self.headers.get("Authorization")))
            payload = json.dumps({"engines": [], "version": "local"}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = Thread(target=server.serve_forever, kwargs={"poll_interval": .05}, daemon=True)
        thread.start()
        config = tmp_path / "config"
        config.mkdir()
        path = config / "tools.json"
        url = f"http://127.0.0.1:{server.server_port}"
        path.write_text(json.dumps({"web_search": {"provider": "disabled", "searxng": {
            "base_url": url, "managed": False, "autostart": False,
        }}}))
        try:
            yield url, requests, path
        finally:
            server.shutdown()
            thread.join(2)


def status(ws, action="status", request=None, **extra):
    msg = {"type": "searxng:" + action, **extra}
    if request is not None:
        msg["request_id"] = request
    ws.send(json.dumps(msg))
    reply = frame(ws, "searxng:status")
    assert reply.get("request_id") == request
    assert "fixture-private" not in json.dumps(reply)
    return reply


def test_explicit_local_probe_tracks_enabled_origin_and_preserves_foreign_service(tmp_path, endpoint):
    url, requests, _ = endpoint
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        assert not status(ws)["ready"] and not requests
        command(ws, "set", "enable", provider="searxng")
        assert not status(ws)["ready"] and not requests
        live = status(ws, request="probe")
        assert live["base_url"] == url and live["ready"] and not live["managed"]
        assert not live["owned"] and not live["running"]
        assert requests == [("/config", None)]
        assert tools(ws)["web_search"]["searxng"]["ready"]
        assert status(ws)["ready"] and requests == [("/config", None)]
        with host.ws(f"&view_role=detached_chat&view_chat_id={chat}") as detached:
            frame(detached, "hello")
            for action in ("start", "stop", "status"):
                assert status(detached, action, "detached")["error"]
        assert status(ws, "start")["error"]
        assert status(ws, "stop")["error"]
        assert status(ws, "start", "bad", docker_image="fixture-private")["error"]
        assert status(ws, "status", "bad", base_url="fixture-private")["error"]
        assert status(ws, "start", "unmanaged")["error"]
        assert not status(ws, "stop", "leave")["owned"]
        assert requests == [("/config", None)]
        assert status(ws, request="probe-again")["ready"]
        assert len(requests) == 2
        host.shutdown()
    assert len(requests) == 2
    assert not (tmp_path / "data/searxng/docker.cid").exists()


def test_non_root_and_stale_targets_never_fall_back_to_loopback_root(tmp_path, endpoint):
    url, requests, path = endpoint
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        for target in (url + "/instance", "https://fixture.invalid/instance"):
            command(ws, "set", "replace", provider="searxng", searxng_base_url=target)
            current = status(ws)
            assert current["base_url"] == target and not current["ready"]
            assert not requests
        command(ws, "set", "local", searxng_base_url=url)
        data = json.loads(path.read_bytes())
        data["changed"] = "fixture-private"
        path.write_text(json.dumps(data))
        assert status(ws, request="stale")["error"]
        assert status(ws, "start", "stale-start")["error"]
        assert not status(ws, "stop", "stop-allowed")["owned"]
        assert not requests
        host.shutdown()


def test_trial_settings_never_contact_saved_service_or_operate_a_container(tmp_path, endpoint):
    url, requests, path = endpoint
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        command(ws, "set", "enable", provider="searxng")
        assert not requests
        host.shutdown()
    saved = path.read_bytes()
    with running(tmp_path, mode="native-trial") as host, host.ws() as ws:
        native_session(ws)
        assert tools(ws)["web_search"]["searxng"]["base_url"] == url
        for request in (None, "copied"):
            cached = status(ws, request=request)
            assert cached["base_url"] == url and not cached["ready"]
            assert not requests
        for action in ("stop", "start"):
            assert status(ws, action, "trial-" + action)["error"]
        host.shutdown()
    assert path.read_bytes() == saved and not requests
    assert not (tmp_path / "data/searxng/docker.cid").exists()

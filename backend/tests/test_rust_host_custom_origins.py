"""Custom endpoint admission with disposable settings and two loopback origins."""

from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import Thread
from types import SimpleNamespace

import pytest

from tests.test_rust_host import BINARY, finish, frame, native_session, running, submit
from tests.test_rust_host_credentials import options


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")
PROVIDER = "custom-fixture"


@contextmanager
def endpoint():
    state = SimpleNamespace(calls=[])

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            state.calls.append(("GET", self.path))
            self.send_error(400)

        def do_POST(self):
            payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            state.calls.append(("POST", self.path, payload["model"], "Authorization" in self.headers))
            reply = {"choices": [{"delta": {"content": "accepted"}, "finish_reason": "stop"}]}
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            self.wfile.write(f"data: {json.dumps(reply)}\n\ndata: [DONE]\n\n".encode())

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        state.base = f"http://127.0.0.1:{server.server_port}/v1"
        worker = Thread(target=server.serve_forever, kwargs={"poll_interval": .05}, daemon=True)
        worker.start()
        try:
            yield state
        finally:
            server.shutdown()
            worker.join(2)


def configure(root, base, override, **endpoint_fields):
    path = root / "config/llm_config.json"
    path.parent.mkdir(exist_ok=True)
    endpoint = {"id": PROVIDER, "name": "Fixture", "model": "test-A", "models": ["test-A", "test-B"],
                "base_url": base, "discover_models": False, **endpoint_fields}
    path.write_text(json.dumps({
        "mode": "cloud",
        "cloud": {"provider": PROVIDER, "model": "test-A", "custom_endpoints": [endpoint],
                  "provider_options": {PROVIDER: override}},
        "action_surface": {"support_matrix": [
            {"profile": "trusted-local.v1", "provider": PROVIDER, "adapter": "openai.*",
             "model": "test-*", "status": "developer"},
        ]},
    }))
    return path


def choose(ws, sid, status):
    ws.send(json.dumps({"type": "mode:set", "scope": "session", "id": sid, "mode": "cloud",
                        "provider": PROVIDER, "model": "test-B", "request_id": "choose"}))
    frame(ws, "session:settings:ack", session_id=sid, request_id="choose", status=status)


def blocked(ws, sid):
    choices = options(ws, sid)
    assert choices["default"] is None
    assert all(row["id"] != PROVIDER for row in choices["providers"])
    choose(ws, sid, "rejected")
    submit(ws, sid, "blocked", "Do not dispatch")
    frame(ws, "chat:rejected", session_id=sid, ticket_id="blocked")


def test_legacy_origin_conflict_blocks_restored_and_explicit_selection(tmp_path):
    with endpoint() as first, endpoint() as other:
        configure(tmp_path, first.base, {})
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            sid = native_session(ws)
            assert options(ws, sid)["current"]["provider"] == PROVIDER
        path = configure(tmp_path, first.base, {"base_url": other.base})
        before = path.read_bytes()
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            assert native_session(ws) == sid
            blocked(ws, sid)
        assert path.read_bytes() == before
        assert first.calls == other.calls == []


@pytest.mark.parametrize("case", ["path", "malformed", "profile", "row-profile"])
def test_ambiguous_custom_settings_exclude_the_route(tmp_path, case):
    with endpoint() as server:
        override = {"path": {"base_url": server.base + "/other"},
                    "malformed": {"base_url": None},
                    "profile": {"profile": {"api_style": "anthropic"}},
                    "row-profile": {}}[case]
        extra = {"profile": {"request_defaults": {"store": True}}} if case == "row-profile" else {}
        configure(tmp_path, server.base, override, **extra)
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            blocked(ws, native_session(ws))
        assert not server.calls


def test_matching_canonical_custom_destination_still_works_anonymously(tmp_path):
    with endpoint() as server:
        configure(tmp_path, server.base, {"base_url": server.base + "/", "profile": {}})
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            sid = native_session(ws)
            assert options(ws, sid)["default"]["provider"] == PROVIDER
            choose(ws, sid, "applied")
            submit(ws, sid, "ok", "Use the selected local fixture.")
            assert finish(ws, sid, "ok") == "accepted"
        assert server.calls == [("POST", "/v1/chat/completions", "test-B", False)]

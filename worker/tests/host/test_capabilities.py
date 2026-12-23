"""Read native model facts without sending inference or starting a model process."""

from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import Thread
from types import SimpleNamespace

import psutil
import pytest

from tests.host.test_host import BINARY, frame, native_session, running
from tests.models.test_local import local


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")


def read(ws, **fields):
    ws.send(json.dumps({"type": "capabilities:get", **fields}))
    return frame(ws, "capabilities")


@contextmanager
def listener(props=None):
    seen = []

    class Handler(BaseHTTPRequestHandler):
        def dispatch(self):
            seen.append((self.command, self.path))
            payload = {"/health": {"status": "ok"}, "/props": props}.get(self.path)
            data = json.dumps(payload).encode()
            self.send_response(200 if payload else 404)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        do_GET = do_POST = dispatch

        def log_message(self, *args):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as httpd:
        thread = Thread(target=httpd.serve_forever, kwargs={"poll_interval": 0.02}, daemon=True)
        thread.start()
        try:
            yield httpd.server_port, seen
        finally:
            httpd.shutdown()
            thread.join(timeout=2)


def configure(tmp_path, **parts):
    path = tmp_path / "config/llm_config.json"
    path.parent.mkdir(exist_ok=True)
    matrix = [{"profile": "trusted-local.v1", "status": "developer"}]
    path.write_text(json.dumps({"action_surface": {"support_matrix": matrix}, **parts}), encoding="utf-8")
    return path


def test_absent_route_does_not_claim_capabilities(tmp_path):
    configure(tmp_path, mode="local", local={})
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        empty = {"type": "capabilities", "source": "unconfigured", "model": "", "ctx_size": 0,
                 "tools": False, "thinking": False, "vision": False}
        assert read(ws) == empty
        assert read(ws, session_id=sid) == {**empty, "provider": "", "session_id": sid}
        assert not psutil.Process(host.proc.pid).children()

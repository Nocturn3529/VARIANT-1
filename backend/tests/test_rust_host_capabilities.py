"""Read native model facts without sending inference or starting a model process."""

from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import Thread
from types import SimpleNamespace

import psutil
import pytest

from model_providers import ProviderRegistry
from model_providers.custom_endpoints import profile_for_endpoint
from model_runtime import capabilities
from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_local import local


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


def test_default_session_detached_and_stale_cloud_capabilities(tmp_path):
    with listener() as (port, traffic):
        endpoint = f"http://127.0.0.1:{port}/v1"
        custom = {"id": "custom-loopback", "name": "Temporary", "model": "unknown-context",
                  "models": ["unknown-context"], "base_url": endpoint}
        cloud = {
            "provider": "deepseek", "model": "deepseek-chat",
            "provider_options": {"deepseek": {
                "synthetic_auth": True, "base_url": endpoint, "models": ["deepseek-chat"],
                "context_windows": {"deepseek-chat": 24576},
            }},
            "custom_endpoints": [custom],
        }
        configure(tmp_path, mode="cloud", cloud=cloud)
        known = capabilities.resolve(SimpleNamespace(
            mode="cloud", cloud_provider="deepseek", get_cloud_model="deepseek-chat",
            provider_profile=ProviderRegistry().get,
            context_limit_tokens=lambda route: cloud["provider_options"][route["provider"]]["context_windows"][route["model"]],
        )).to_dict()
        custom_caps = capabilities.resolve(SimpleNamespace(
            mode="cloud", cloud_provider=custom["id"], get_cloud_model=custom["model"],
            provider_profile=lambda _: profile_for_endpoint(custom),
        )).to_dict()
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            sid = native_session(ws)
            assert read(ws) == {"type": "capabilities", **known}
            ws.send(json.dumps({"type": "mode:set", "mode": "cloud", "scope": "default",
                                "provider": custom["id"], "model": custom["model"], "request_id": "set"}))
            frame(ws, "mode:ack", request_id="set", status="applied")
            assert read(ws, request_id="default", model="untrusted", provider="fake", ctx_size=1) == {
                "type": "capabilities", "request_id": "default", **custom_caps,
            }
            expected = {"type": "capabilities", "session_id": sid, "provider": "deepseek", **known}
            for scope in ({"session_id": sid}, {"id": sid}, {"chat_id": sid}, {"scope": "session"}):
                assert read(ws, request_id="pinned", **scope) == {**expected, "request_id": "pinned"}
            ws.send('{"type":"chat:session:new","request_id":"next"}')
            other = frame(ws, "chat:session")["navigation"]["effective_id"]
            assert read(ws, scope="session") == {"type": "capabilities", "session_id": other,
                                                  "provider": custom["id"], **custom_caps}
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
                assert native_session(detached) == sid
                assert read(detached) == expected
                assert read(detached, scope="default") == expected
                detached.send(json.dumps({"type": "capabilities:get", "session_id": other}))
                frame(detached, "error", error="detached_chat_owner_mismatch")
            for invalid, error in [
                ({"session_id": "missing"}, "unknown_session"),
                ({"id": sid, "session_id": other}, "invalid_scope"),
                ({"id": sid, "scope": "default"}, "invalid_scope"),
                ({"chat_id": ["wrong"]}, "invalid_session"),
                ({"scope": "other"}, "invalid_scope"),
            ]:
                ws.send(json.dumps({"type": "capabilities:get", "request_id": "bad", **invalid}))
                frame(ws, "error", error=error, request_id="bad")
            assert not psutil.Process(host.proc.pid).children()
            assert not traffic

        cloud.pop("provider_options")
        cloud.update(provider=custom["id"], model=custom["model"])
        configure(tmp_path, mode="cloud", cloud=cloud)
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            assert native_session(ws) == other
            assert read(ws, session_id=sid) == {
                **expected, "vision": False, "tools": False, "thinking": False, "ctx_size": 0,
            }
            assert read(ws) == {"type": "capabilities", **custom_caps}
            assert not traffic


def test_local_snapshot_changes_only_when_runtime_changes(tmp_path):
    models = tmp_path / "models/user"
    models.mkdir(parents=True)
    model = models / "Qwen-3-Vision.gguf"
    projector = models / "mmproj-Qwen-3-Vision.gguf"
    for path in (model, projector):
        path.write_bytes(b"fixture")
    props = {"model_path": str(model.resolve()), "default_generation_settings": {"n_ctx": 32768},
             "chat_template": "enable_thinking"}
    with listener(props) as (port, traffic):
        configure(tmp_path, mode="local", local={"autostart": False, "port": port, "ctx_size": "auto",
                                                  "model": model.name, "mmproj": projector.name})
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            sid = native_session(ws)
            offline = {"type": "capabilities", "source": "local", "model": str(model.resolve()),
                       "tools": True, "vision": True, "ctx_size": 0, "thinking": False}
            assert read(ws) == offline
            assert not traffic
            inventory = local(ws, "get", "rows")
            local(ws, "activate", "load", model_id=inventory["installed"][0]["id"])
            calls = list(traffic)
            assert calls == [("GET", "/health"), ("GET", "/props")]
            expected = capabilities.resolve_local(SimpleNamespace(
                model=str(model.resolve()), mmproj=str(projector), supports_reasoning=True, ctx_size=32768,
            )).to_dict()
            assert read(ws) == {"type": "capabilities", **expected}
            assert read(ws, session_id=sid) == {"type": "capabilities", **expected,
                                                  "provider": "local", "session_id": sid}
            local(ws, "eject", "eject")
            assert read(ws) == offline
            projector.unlink()
            assert read(ws, id=sid) == {**offline, "tools": False, "vision": False,
                                        "provider": "local", "session_id": sid}
            assert not psutil.Process(host.proc.pid).children()
            assert traffic == calls


def test_absent_route_does_not_claim_capabilities(tmp_path):
    configure(tmp_path, mode="local", local={})
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        empty = {"type": "capabilities", "source": "unconfigured", "model": "", "ctx_size": 0,
                 "tools": False, "thinking": False, "vision": False}
        assert read(ws) == empty
        assert read(ws, session_id=sid) == {**empty, "provider": "", "session_id": sid}
        assert not psutil.Process(host.proc.pid).children()

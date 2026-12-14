"""A text-only rejection cannot authorize an image transfer to a different model."""

import json

import pytest

from tests.test_rust_host import BINARY, frame, native_session, provider, running
from tests.test_rust_host_budget import options
from tests.test_rust_host_inline_attachments import IMAGE
from tests.test_rust_host_local_attachment import Handler, Listener
from tests.test_rust_host_media import request
from tests.test_rust_host_provider_recovery import BACKUP, save


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


class TextOnly(Handler):
    def do_GET(self):
        self.record()
        if self.path == "/health":
            return self.respond(200, "application/json", b'{"status":"ok"}')
        if self.path == "/props":
            props = {"model_path": self.server.model, "slots": [{"ctx_size": 32768}]}
            return self.respond(200, "application/json", json.dumps(props).encode())
        self.respond(404, "text/plain", b"")

    def do_POST(self):
        self.record()
        data = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        if self.path == "/v1/chat/completions":
            self.server.posts.append(json.loads(data))
            return self.respond(400, "application/json", b'{"error":{"message":"model does not support images"}}')
        self.respond(404, "text/plain", b"")


@pytest.mark.parametrize("offer", [False, True])
def test_native_rejected_image_stays_on_the_local_connection(tmp_path, provider, offer):
    model = tmp_path / "models/user/offline.gguf"
    model.parent.mkdir(parents=True)
    model.write_bytes(b"GGUF fixture")
    with Listener() as local:
        local.RequestHandlerClass = TextOnly
        local.model = str(model.resolve())
        path = tmp_path / "config/llm_config.json"
        config = json.loads(path.read_bytes())
        config.update(mode="local", local={
            "autostart": False, "prewarm": False, "port": local.server_port,
            "model": local.model, "ctx_size": "auto",
        })
        config["action_surface"]["support_matrix"].append({
            "profile": "trusted-local.v1", "provider": "local", "model": "*.gguf",
            "adapter": "llama_cpp.chat_completions", "status": "developer",
        })
        path.write_text(json.dumps(config))
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            sid = native_session(ws)
            current = options(ws, sid)["current"]
            assert current["mode"] == "local" and current["model"] == local.model
            if offer:
                updated = save(ws, {"enabled": True, "fallback_routes": [BACKUP],
                                    "auxiliary_routes": {"vision": [BACKUP]}})
                assert not updated["capabilities"]["auxiliary_dispatch"]
            request(ws, sid, "local-picture", "Describe the fixture", attachments=[IMAGE])
            done = frame(ws, "done", ticket_id="local-picture")
            frame(ws, "run:settled", run_id=done["run_id"])
            assert done["status"] == "error" and done["receipt"]["provider_attempts"] == 1
            assert options(ws, sid)["current"] == current
            assert not provider.searches and not provider.calls
            host.shutdown()
        only_local, = local.posts
        assert "data:image/png;base64," in json.dumps(only_local["messages"])
        assert not local.sent_credentials and not provider.calls

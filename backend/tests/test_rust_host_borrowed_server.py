"""Verify local llama.cpp traffic stays on the exact connection that confirmed the GGUF."""

from contextlib import contextmanager
import json

import pytest

from tests.test_rust_host import BINARY, automation_result, frame, native_session, running, submit
from tests.test_rust_host_benchmark import start, wait
from tests.test_rust_host_http import CHAT, request
from tests.test_rust_host_capabilities import configure
from tests.test_rust_host_local_attachment import ANSWER, Handler, Listener, PRIVATE


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


class Borrowed(Handler):
    def do_POST(self):
        if self.path != "/tokenize":
            return super().do_POST()
        self.record()
        self.server.posts.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
        self.respond(200, "application/json", b'{"tokens":[2,5,8]}')

    def do_GET(self):
        self.record()
        if self.path == "/health":
            return self.respond(200, "application/json", b'{"status":"ok"}')
        if self.path != "/props":
            return self.respond(404, "text/plain", b"")
        server = self.server
        if server.replacement is None:
            server.shutdown()
            server.server_close()
            server.replacement = Listener(server.server_port)
        body = json.dumps({"model_path": server.path, "slots": [{"ctx_size": 32768}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        if server.lost:
            self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)
        self.wfile.flush()


@contextmanager
def borrowed(tmp_path, *, lost):
    path = tmp_path / "models/user/borrowed.gguf"
    path.parent.mkdir(parents=True)
    path.write_bytes(b"GGUFtest")
    with Listener() as original:
        original.RequestHandlerClass = Borrowed
        original.lost = lost
        original.replacement = None
        original.path = str(path.resolve())
        configure(tmp_path, mode="local", local={
            "autostart": False, "prewarm": True, "port": original.server_port,
            "model": original.path, "ctx_size": "auto",
        })
        try:
            yield original
        finally:
            if original.replacement is not None:
                original.replacement.stop()


@pytest.mark.parametrize("lost", [False, True])
def test_default_chat_never_delivers_a_prompt_to_a_replacement_listener(tmp_path, lost):
    with borrowed(tmp_path, lost=lost) as local, running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        ws.send(json.dumps({"type": "model:options", "id": sid, "request_id": "choices"}))
        current = frame(ws, "model:options", session_id=sid, request_id="choices")["current"]
        assert current["mode"] == "local" and current["model"] == local.path
        local.idle()
        submit(ws, sid, "first", PRIVATE)
        run = frame(ws, "start", session_id=sid, ticket_id="first")["run_id"]
        result = frame(ws, "done", run_id=run)
        frame(ws, "run:settled", run_id=run)
        assert local.replacement is not None
        leaked = any(PRIVATE in json.dumps(body) for body in local.replacement.posts)
        assert not leaked, "The replacement received a private prompt"
        local.replacement.idle()
        assert not local.sent_credentials
        if lost:
            assert not local.posts and result["status"] == "error"
        else:
            assert result["status"] == "ok" and result["text"] == ANSWER
            assert len(local.posts) == 1 and PRIVATE in json.dumps(local.posts[0])
        host.shutdown()


@pytest.mark.parametrize("lost", [False, True])
@pytest.mark.parametrize("path", ["/v1/tokenize", CHAT])
def test_authenticated_inference_uses_the_verified_connection(tmp_path, lost, path):
    with borrowed(tmp_path, lost=lost) as local, running(tmp_path, mode="native") as host:
        assert request(host, "/status").status_code == 200
        local.idle()
        body = {"content": PRIVATE} if path != CHAT else {
            "messages": [{"role": "user", "content": PRIVATE}], "stream": True,
        }
        result = request(host, path, body)
        assert local.replacement is not None
        local.replacement.idle()
        assert not local.sent_credentials
        if lost:
            assert result.status_code in (502, 503)
            assert not local.posts
            assert request(host, path, body).status_code == 503
            local.replacement.idle()
        else:
            assert result.status_code == 200
            assert len(local.posts) == 1 and PRIVATE in json.dumps(local.posts[0])
            if path == CHAT:
                assert "data: [DONE]" in result.text
            else:
                assert result.json() == {"count": 3}
        host.shutdown()


@pytest.mark.parametrize("lost", [False, True])
def test_local_benchmark_cannot_redial_between_verification_and_generation(tmp_path, lost):
    with borrowed(tmp_path, lost=lost) as local, running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        local.idle()
        job = start(ws, "", rounds=2)
        wait(ws, job, "failed" if lost else "done")
        assert local.replacement is not None
        local.replacement.idle()
        assert not local.sent_credentials
        assert len(local.posts) == (0 if lost else 2)
        host.shutdown()


@pytest.mark.parametrize("lost", [False, True])
def test_automation_never_borrows_a_replacement_on_the_same_port(tmp_path, lost):
    with borrowed(tmp_path, lost=lost) as local, running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        ws.send(json.dumps({"type": "automation:add", "name": "Local", "prompt": PRIVATE,
                            "trigger": {"type": "interval", "seconds": 3600},
                            "request_id": "add", "create_request_id": "create"}))
        task = frame(ws, "automation:accepted", action="add")["id"]
        local.idle()
        for attempt in range(2):
            ws.send(json.dumps({"type": "automation:run", "id": task, "request_id": f"run-{attempt}"}))
            job = frame(ws, "automation:accepted", action="run")["job_id"]
            answer = automation_result(ws, task, job)
            assert local.replacement is not None
            local.replacement.idle()
            assert not local.sent_credentials
            if lost:
                assert answer["status"] != "ok" and not local.posts
            else:
                assert answer["status"] == "ok"
                assert len(local.posts) == attempt + 1
                assert PRIVATE in json.dumps(local.posts[-1])
        host.shutdown()


def test_changed_model_revokes_a_live_connection_even_if_the_old_name_returns(tmp_path):
    with borrowed(tmp_path, lost=False) as local, running(tmp_path, mode="native") as host:
        assert request(host, "/tokenize", {"text": "first"}).json() == {"count": 3}
        assert len(local.posts) == 1
        expected = local.path
        local.path = str(tmp_path.resolve() / "different.gguf")
        assert request(host, "/tokenize", {"text": PRIVATE}).status_code == 503
        assert not request(host, "/status").json()["ready"]
        after = list(local.requests)
        local.path = expected
        assert request(host, "/tokenize", {"text": PRIVATE}).status_code == 503
        assert local.requests == after
        assert local.posts == [{"content": "first"}]
        local.replacement.idle()
        host.shutdown()


def test_a_second_turn_reuses_the_borrowed_connection_after_a_chunked_reply(tmp_path):
    import time

    class Chunked(Borrowed):
        def respond(self, status, mime, body):
            if mime != "text/event-stream":
                return super().respond(status, mime, body)
            self.send_response(status)
            self.send_header("Content-Type", mime)
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()
            self.wfile.write(f"{len(body):x}\r\n".encode() + body + b"\r\n")
            self.wfile.flush()
            time.sleep(.15)
            try:
                self.wfile.write(b"2\r\n\r\n\r\n0\r\n\r\n")
                self.wfile.flush()
            except OSError:
                pass

    with borrowed(tmp_path, lost=False) as local:
        local.RequestHandlerClass = Chunked
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            sid = native_session(ws)
            for ticket in ("first", "second"):
                submit(ws, sid, ticket, f"only on the checked server {ticket}")
                run = frame(ws, "start", session_id=sid, ticket_id=ticket)["run_id"]
                result = frame(ws, "done", run_id=run)
                frame(ws, "run:settled", run_id=run)
                assert result["status"] == "ok" and result["text"] == ANSWER
            assert len(local.posts) == 2
            local.replacement.idle()
            host.shutdown()

"""First local notebook turn with the shipped settings and no credential setup."""

import json
from pathlib import Path

import psutil
import pytest

from tests.host import test_host as api
from tests.host.test_host import BINARY, ROOT, finish, frame, inventory, native_session, running, submit, worker_reply
from tests.host.test_budget import options
from tests.models.test_local import select
from tests.models.test_local_attachment import Handler, Listener
from tests.packaging.test_onboarding import fresh
from tests.packaging.test_packaged import bundle, copy_package
from tests.integrations.test_speech_review import change, read as read_voice


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
CELL = "import sys\nprint('first cell', bool(getattr(sys, 'frozen', False)), 6 * 7)"
ANSWER = "First notebook turn finished."


class FirstCell(Handler):
    def do_GET(self):
        self.record()
        if self.path == "/health":
            return self.respond(200, "application/json", b'{"status":"ok"}')
        if self.path == "/props":
            body = {"model_path": self.server.path, "slots": [{"ctx_size": 32768}]}
            return self.respond(200, "application/json", json.dumps(body).encode())
        self.respond(404, "text/plain", b"")

    def do_POST(self):
        self.record()
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == "/tokenize":
            return self.respond(200, "application/json", b'{"tokens":[2,5,8]}')
        if self.path != "/v1/chat/completions":
            return self.respond(404, "text/plain", b"")
        self.server.calls.append(body)
        if len(self.server.calls) == 1:
            tool = {"name": "ipython", "arguments": json.dumps({"code": CELL})}
            call = {"index": 0, "type": "function", "id": "test-call", "function": tool}
            delta, reason = {"role": "assistant", "tool_calls": [call]}, "tool_calls"
        elif len(self.server.calls) == 2:
            delta, reason = {"role": "assistant", "content": ANSWER}, "stop"
        else:
            return self.respond(409, "text/plain", b"")
        events = [
            {"choices": [{"index": 0, "delta": delta, "finish_reason": None}]},
            {"choices": [{"index": 0, "delta": {}, "finish_reason": reason}]},
            {"choices": [], "usage": {"prompt_tokens": 22, "completion_tokens": 3}},
        ]
        stream = "".join(f"data: {json.dumps(event)}\n\n" for event in events) + "data: [DONE]\n\n"
        self.respond(200, "text/event-stream", stream.encode())


def check_idle(host, ws):
    ws.send('{"type":"config:get","request_id":"cold-settings"}')
    state = frame(ws, "config", request_id="cold-settings")
    assert state["voice"]["tts"]["provider"] == "kokoro"
    assert not state["voice"]["tts"]["available"]
    assert not psutil.Process(host.proc.pid).children()
    assert not (host.profile / "data/speech/workers").exists()


@pytest.mark.parametrize("layout", ["source", "packaged"])
def test_empty_profile_first_local_cell(tmp_path, fresh, request, monkeypatch, layout):
    original = api.environment

    def unconfigured(profile, owner):
        env = original(profile, owner)
        for key in ("VARIANT1_CONFIG", "VARIANT1_LLM_CONFIG", "VARIANT1_SECRETSTORE_KEY"):
            env.pop(key, None)
        return env

    monkeypatch.setattr(api, "environment", unconfigured)
    if layout == "packaged":
        app, _, worker = request.getfixturevalue("bundle")
        copy_package(worker)
        assert not (app / "worker").exists()
        assert not (app / "backend").exists()
        before = sorted(app.rglob("*"))

    config = tmp_path / "config"
    assert not config.exists()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            assert options(ws, sid)["current"] is None
            submit(ws, sid, "no-model", "Wait for a model choice")
            frame(ws, "chat:rejected", session_id=sid, ticket_id="no-model", error="model_selection_required")
            assert not inventory(ws)
            check_idle(host, ws)
        host.shutdown()
        assert not host.record.exists()
    for name in ("llm_config", "tools", "messaging"):
        assert (config / f"{name}.json").read_bytes() == (ROOT / f"config/{name}.default.json").read_bytes()

    model = tmp_path / "models/user/qwen3.5-4b.gguf"
    model.parent.mkdir(parents=True, exist_ok=True)
    model.write_bytes(b"GGUFtest")
    with Listener() as local:
        local.RequestHandlerClass = FirstCell
        local.calls = []
        local.path = str(model.resolve())
        settings = config / "llm_config.json"
        data = json.loads(settings.read_bytes())
        data["local"].update(autostart=False, port=local.server_port, model=local.path)
        settings.write_text(json.dumps(data))
        with running(tmp_path, mode="native") as host:
            with host.ws() as ws:
                assert native_session(ws) == sid
                assert not inventory(ws)
                check_idle(host, ws)
                assert options(ws, sid)["current"] is None
                local.idle()
                select(ws, sid, local.path, "local-choice", True)
                assert options(ws, sid)["current"]["model"] == local.path
                assert not local.calls
                submit(ws, sid, "first", "Run a single Python cell")
                assert finish(ws, sid, "first") == ANSWER
                result = worker_reply(local)
                assert result["status"] == "ok"
                assert result["text"].strip() == f"first cell {layout == 'packaged'} 42"
                current, = inventory(ws)
                child = psutil.Process(current["pid"])
                if layout == "packaged":
                    assert child.ppid() == host.proc.pid
                    assert Path(child.exe()).samefile(worker)
                else:
                    api.check_source_worker(host, child)
            host.shutdown()
            assert not child.is_running() and not host.record.exists()
        assert len(local.calls) == 2
        assert "Wait for a model choice" not in json.dumps(local.calls)
        assert "Run a single Python cell" in json.dumps(local.calls[0])
        assert any(tool["function"]["name"] == "ipython" for tool in local.calls[0]["tools"])
        requests = list(local.requests)
        with running(tmp_path, mode="native") as host:
            with host.ws() as ws:
                assert native_session(ws) == sid
                assert options(ws, sid)["current"]["model"] == local.path
                read_voice(ws, "wrong-session", "unscoped", ok=False)
                check_idle(host, ws)
                reply = read_voice(ws, sid)
                assert not reply["voice"]["tts"]["available"]
                if layout == "packaged":
                    edge, = (p for p in reply["voice"]["tts"]["providers"] if p["id"] == "edge")
                    assert edge["available"]
                    assert not list((tmp_path / "data/speech/workers").iterdir())
                    change(ws, reply, "select-voice", "tts_provider", "edge")
            host.shutdown()
        if layout == "packaged":
            with running(tmp_path, mode="native") as host:
                with host.ws() as ws:
                    assert native_session(ws) == sid
                    ws.send('{"type":"config:get","request_id":"selected"}')
                    tts = frame(ws, "config", request_id="selected")["voice"]["tts"]
                    assert tts["provider"] == "edge" and tts["available"] and not tts["enabled"]
                    assert not psutil.Process(host.proc.pid).children()
                host.shutdown()
        assert local.requests == requests
        assert not local.sent_credentials

    assert not (tmp_path / "private/secretstore.key").exists()
    assert not (tmp_path / "sk").exists()
    if layout == "packaged":
        assert sorted(app.rglob("*")) == before

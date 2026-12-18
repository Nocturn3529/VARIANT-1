import base64
import json
import os
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest

from tests import test_rust_host as api
from tests.test_rust_host import BINARY, ROOT, frame, native_session, running


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
TOKENS = {"tts": "synthetic-preview-key", "stt": "synthetic-recording-key"}
SAMPLE = b"RIFF\x0c\x00\x00\x00WAVEsynthetic"


def request(ws, kind, request_id, **message):
    ws.send(json.dumps({"type": kind, "request_id": request_id, **message}))


def status(ws):
    request(ws, "config:get", "speech-settings")
    return frame(ws, "config", request_id="speech-settings")["voice"]


def store(ws, capability, *, accepted=True):
    request(ws, "speech:credential:set", capability, capability=capability,
            provider="openai", key=TOKENS[capability])
    frame(ws, "speech:accepted" if accepted else "speech:rejected", request_id=capability)
    if accepted:
        assert frame(ws, "engine")["voice"][capability]["available"]


@pytest.fixture
def options(tmp_path, monkeypatch):
    key = tmp_path / "service-key"
    key.write_bytes(base64.urlsafe_b64encode(os.urandom(32)))
    key.chmod(0o600)
    original = api.environment

    def environment(profile, owner):
        return {**original(profile, owner), "VARIANT1_RUST_SERVICE_CREDENTIALS": str(key)}

    monkeypatch.setattr(api, "environment", environment)
    return key


@pytest.fixture
def endpoint(tmp_path):
    received, entered, released = [], threading.Event(), threading.Event()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_POST(self):
            body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
            capability = "tts" if self.path == "/v1/audio/speech" else "stt"
            authorized = self.headers.get("Authorization") == "Bearer " + TOKENS[capability]
            received.append((self.path, authorized, body))
            if b"hold-transcription" in body:
                entered.set()
                released.wait(8)
            audio = capability == "tts"
            result = SAMPLE if audio else json.dumps({"text": "Ω synthetic"}).encode()
            try:
                self.send_response(200 if authorized else 401)
                self.send_header("Content-Type", "audio/wav" if audio else "application/json")
                self.send_header("Content-Length", str(len(result)))
                self.end_headers()
                self.wfile.write(result)
            except OSError:
                pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        base = f"http://127.0.0.1:{server.server_port}/v1"
        config = json.loads((ROOT / "config/llm_config.default.json").read_bytes())
        config["other_settings"] = {"unrelated": 123}
        for capability in TOKENS:
            config["voice"][capability + "_provider"] = "openai"
            config["voice"][capability] = {"openai": {"base_url": base}}
        path = tmp_path / "config/llm_config.json"
        path.parent.mkdir()
        path.write_text(json.dumps(config), encoding="utf-8")
        thread = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        thread.start()
        try:
            yield path, base, received, entered
        finally:
            released.set()
            server.shutdown()
            thread.join(timeout=3)
            assert not thread.is_alive()
        for token in TOKENS.values():
            assert token.encode() not in path.read_bytes()
            assert token.encode() not in (tmp_path / "host.log").read_bytes()


def test_speech_disabled_credentials_are_static_and_window_writes_restricted(tmp_path, endpoint):
    path, _, calls, _ = endpoint
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            assert not status(ws)["tts"]["available"]
            store(ws, "tts", accepted=False)
            request(ws, "tts:voices", "catalog")
            voices = frame(ws, "tts:voices", provider="openai")
            assert "alloy" in {item["id"] for item in voices["items"]}
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
                frame(detached, "hello")
                request(detached, "tts:set", "detached", key="speed", value=1.25)
                frame(detached, "speech:rejected", request_id="detached")
                store(detached, "stt", accepted=False)
            assert status(ws)["tts"]["speed"] == 1.0
        host.shutdown()
    assert path.read_bytes() == before
    assert calls == []


def test_speech_encrypted_keys_reload_clear_and_refuse_changed_endpoint(tmp_path, options, endpoint):
    path, base, calls, _ = endpoint
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
                frame(detached, "hello")
                store(ws, "tts")
                assert frame(detached, "engine")["voice"]["tts"]["available"]
                request(detached, "speech:credential:clear", "clear", capability="tts", provider="openai")
                frame(detached, "speech:rejected", request_id="clear")
            request(ws, "tts:set", "speed", key="speed", value=1.25)
            frame(ws, "speech:accepted", request_id="speed")
            assert frame(ws, "engine")["voice"]["tts"]["speed"] == 1.25
        host.shutdown()

    doc = json.loads(path.read_bytes())
    assert doc["other_settings"] == {"unrelated": 123}
    row, = doc["cloud"]["credential_pools"]["service-tts-openai"]
    assert row["base_url"] == base
    if os.name == "nt":
        assert row["secret"].startswith("dpapi:")
    else:
        from cryptography.fernet import Fernet
        assert row["secret"].startswith("fernet:")
        assert Fernet(options.read_bytes()).decrypt(row["secret"][7:].encode()) == TOKENS["tts"].encode()

    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            voice = status(ws)
            assert voice["tts"]["available"] and voice["tts"]["speed"] == 1.25
            assert not voice["stt"]["available"]
            request(ws, "tts:set", "switch", key="tts_options", value={
                "provider": "openai", "fields": {"base_url": base + "/other", "extra": [{"api_key": TOKENS["tts"]}]}
            })
            frame(ws, "speech:accepted", request_id="switch")
            changed = frame(ws, "engine")["voice"]
            assert not changed["tts"]["available"]
            assert TOKENS["tts"] not in json.dumps(changed)
            request(ws, "tts:preview", "blocked", purpose="chat", session_id=sid, text="must not send")
            assert frame(ws, "tts:preview", request_id="blocked")["error"]
            request(ws, "speech:credential:clear", "clear", capability="tts", provider="openai")
            frame(ws, "speech:accepted", request_id="clear")
            assert not status(ws)["tts"]["available"]
        host.shutdown()
    cloud = json.loads(path.read_bytes())["cloud"]
    assert "service-tts-openai" not in cloud["credential_pools"]
    assert cloud["credential_revisions"]["service-tts-openai"] == 2
    assert calls == []


def test_speech_requests_stay_on_origin_socket_and_transcription_stops_on_switch(tmp_path, options, endpoint):
    _, _, calls, entered = endpoint
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            store(ws, "tts")
            store(ws, "stt")
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
                frame(detached, "hello")
                request(ws, "tts:preview", "stale", purpose="chat", session_id="other")
                assert frame(ws, "tts:preview", request_id="stale")["error"]
                for _ in range(2):
                    request(ws, "tts:preview", "sample", session_id=sid, purpose="chat", text="local speech")
                preview = frame(ws, "tts:preview", request_id="sample", session_id=sid)
                assert preview["mime_type"] == "audio/wav" and base64.b64decode(preview["audio"]) == SAMPLE
                request(ws, "voice:transcribe", "record", session_id=sid, audio=base64.b64encode(SAMPLE).decode())
                assert frame(ws, "transcript", request_id="record", session_id=sid)["text"] == "Ω synthetic"
                request(ws, "voice:transcribe", "hold", session_id=sid,
                        audio=base64.b64encode(b"hold-transcription").decode())
                assert entered.wait(5)
                request(ws, "chat:session:new", "next")
                cancelled = frame(ws, "transcript", request_id="hold", session_id=sid)
                assert cancelled["cancelled"] and cancelled["text"] == ""
                assert frame(ws, "chat:session")["session"]["id"] != sid
                request(detached, "config:get", "barrier")
                while True:
                    reply = json.loads(detached.recv(timeout=4))
                    assert reply["type"] not in {"transcript", "tts:preview"}
                    assert all(token not in json.dumps(reply) for token in TOKENS.values())
                    if reply.get("request_id") == "barrier":
                        break
        host.shutdown()
    assert [(path, ok) for path, ok, _ in calls] == [
        ("/v1/audio/speech", True), ("/v1/audio/transcriptions", True), ("/v1/audio/transcriptions", True)
    ]
    assert json.loads(calls[0][2])["input"] == "local speech"
    assert SAMPLE in calls[1][2] and b'audio.wav' in calls[1][2]

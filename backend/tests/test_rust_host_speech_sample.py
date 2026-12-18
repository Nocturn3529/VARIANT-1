"""Reviewed voice samples use only disposable profiles and inert loopback audio."""

import base64
import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest

from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_credentials import FIRST, command, selected
from tests.test_rust_host_speech import SAMPLE, TOKENS, endpoint, options, request, store
from tests.test_rust_host_speech_credentials import trusted
from tests.test_rust_host_speech_review import change, read
from tests.test_rust_host_windows import moved, open_window, pinned


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
PHRASE = "Hello from VARIANT-1."


def review(ws, chat, base, credential="dedicated"):
    state = read(ws, chat)
    voice = state["voice"]
    tts = voice["tts"]
    assert tts["available"]
    assert voice["sample"] == {
        "schema": "variant1.speech-sample.v1", "text": PHRASE, "credential": credential,
        "provider": tts["provider"], "destination": base, "voice": tts["voice"],
        "speed": tts["speed"],
    }
    return state


def ask(ws, state, rid, **changes):
    body = dict(session_id=state["session_id"], expected_revision=state["revision"],
                approved=True, sample=state["voice"]["sample"])
    request(ws, "speech:sample", rid, **{**body, **changes})


def result(ws, state, rid, status="unavailable"):
    reply = frame(ws, "speech:sampled", session_id=state["session_id"], request_id=rid)
    expected = dict(type="speech:sampled", session_id=state["session_id"], request_id=rid,
                    expected_revision=state["revision"], status=status, ok=status != "unavailable")
    if status == "ready":
        expected.update(mime_type="audio/wav", audio=base64.b64encode(SAMPLE).decode())
    assert reply == expected
    assert not any(token in json.dumps(reply) for token in TOKENS.values())


def test_sample_one_exact_phrase_and_one_dedicated_key_only_after_approval(tmp_path, endpoint, options):
    path, base, calls, _ = endpoint
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        assert "sample" not in read(ws, chat)["voice"]
        store(ws, "tts")
        before = path.read_bytes()
        state = review(ws, chat, base)
        ask(ws, state, "back", approved=False)
        result(ws, state, "back", "declined")
        ask(ws, state, "replay")
        result(ws, state, "replay")
        state = review(ws, chat, base)
        assert not calls
        ask(ws, state, "play")
        result(ws, state, "play", "ready")
        ask(ws, state, "again")
        result(ws, state, "again")
        assert path.read_bytes() == before
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == chat
        ask(ws, state, "after-restart")
        result(ws, state, "after-restart")
        review(ws, chat, base)
    (url, signed, body), = calls
    assert signed and url == "/v1/audio/speech"
    sample = state["voice"]["sample"]
    assert json.loads(body) == {"input": PHRASE, "response_format": "wav", "model": "gpt-4o-mini-tts",
                                "voice": sample["voice"], "speed": sample["speed"]}


def test_sample_cannot_be_rewritten_or_repurposed_for_a_reply(tmp_path, endpoint, options):
    _, base, calls, _ = endpoint
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        store(ws, "tts")
        for index, edit in enumerate((
            {"text": "chat text"}, {"voice": "replacement"}, {"speed": 2.5},
            {"credential": "none"}, {"destination": base + "/other"}, {"provider": "kokoro"},
            {"schema": ""}, {"ref_audio": "reference"}, {"purpose": "chat"},
        )):
            state = review(ws, chat, base)
            ask(ws, state, f"edit{index}", sample={**state["voice"]["sample"], **edit})
            result(ws, state, f"edit{index}")
            ask(ws, state, f"again{index}")
            result(ws, state, f"again{index}")
        for index, edit in enumerate(({"text": "private"}, {"approved": "true"}, {"audio": ""})):
            state = review(ws, chat, base)
            ask(ws, state, f"extra{index}", **edit)
            result(ws, state, f"extra{index}")
        state = review(ws, chat, base)
        ask(ws, state, "read")
        result(ws, state, "read")
    assert not calls


def test_sample_view_and_settings_changes_retire_approval(tmp_path, endpoint, options):
    path, base, calls, _ = endpoint
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as other:
        chat = native_session(ws)
        assert native_session(other) == chat
        store(ws, "tts")
        state = review(ws, chat, base)
        ask(other, state, "foreign")
        result(other, state, "foreign")
        with host.ws(pinned(chat, view_handoff=1)) as child:
            key = open_window(child, chat)
            moved(ws, child, chat, key)
            ask(child, state, "pinned")
            result(child, state, "pinned")
            moved(child, ws, chat, key, "return", "back")
        ask(ws, state, "returned")
        result(ws, state, "returned")
        state = review(ws, chat, base)
        change(other, read(other, chat), "changed", "speed", 1.2)
        ask(ws, state, "retired")
        result(ws, state, "retired")
        state = review(ws, chat, base)
        doc = json.loads(path.read_bytes())
        doc["voice"]["tts"]["openai"]["base_url"] = base + "/other"
        path.write_text(json.dumps(doc), encoding="utf-8")
        ask(ws, state, "moved")
        result(ws, state, "moved")
    assert not calls


def test_general_model_key_never_becomes_a_sample_key(tmp_path, trusted, selected):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        command(ws, "add", "shared", key=FIRST)
        voice = read(ws, chat)["voice"]
        assert voice["tts"]["available"] and "sample" not in voice


@pytest.fixture
def anonymous(endpoint):
    path, _, previous, _ = endpoint
    calls, entered, release = [], threading.Event(), threading.Event()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_POST(self):
            body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
            calls.append((self.path, self.headers.get("Authorization"), json.loads(body)))
            entered.set()
            if self.server.hold:
                release.wait(8)
            try:
                self.send_response(self.server.code)
                self.send_header("Location", self.server.base + "/other")
                self.send_header("Content-Type", "audio/wav")
                self.send_header("Content-Length", str(len(self.server.data)))
                self.end_headers()
                self.wfile.write(self.server.data)
            except OSError:
                pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        server.base = f"http://127.0.0.1:{server.server_port}/v1"
        server.code, server.data, server.hold = 200, SAMPLE, False
        cfg = json.loads(path.read_bytes())
        cfg["voice"].update(tts_provider="kokoro", tts={"kokoro": {"base_url": server.base}})
        path.write_text(json.dumps(cfg), encoding="utf-8")
        thread = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        thread.start()
        try:
            yield server, calls, entered
        finally:
            release.set()
            server.shutdown()
            thread.join(timeout=3)
            assert not thread.is_alive() and not previous


def test_reviewed_unkeyed_loopback_service_excludes_trial(tmp_path, anonymous):
    server, calls, _ = anonymous
    with running(tmp_path, mode="native-trial") as host, host.ws() as ws:
        chat = frame(ws, "hello", speech_sample=False)["view_chat_id"]
        ws.send(json.dumps({"type": "chat:session:get", "id": chat}))
        frame(ws, "chat:session")
        state = read(ws, chat)
        assert "sample" not in state["voice"]
        tts = state["voice"]["tts"]
        state["voice"]["sample"] = {
            "schema": "variant1.speech-sample.v1", "text": PHRASE, "credential": "none",
            "provider": tts["provider"], "destination": server.base, "voice": tts["voice"],
            "speed": tts["speed"],
        }
        ask(ws, state, "trial")
        result(ws, state, "trial")
        assert not calls
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = frame(ws, "hello", speech_sample=True)["view_chat_id"]
        ws.send(json.dumps({"type": "chat:session:get", "id": chat}))
        frame(ws, "chat:session")
        state = review(ws, chat, server.base, "none")
        ask(ws, state, "play")
        result(ws, state, "play", "ready")
    (url, auth, payload), = calls
    assert url == "/v1/audio/speech" and auth is None and payload["input"] == PHRASE


@pytest.mark.parametrize("fault", ["redirect", "oversize", "non-audio"])
def test_bad_sample_response_is_terminal(tmp_path, anonymous, fault):
    server, calls, _ = anonymous
    if fault == "redirect":
        server.code = 307
    elif fault == "oversize":
        server.data = SAMPLE + bytes(4 << 20)
    else:
        server.data = b"untrusted service response"
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        state = review(ws, chat, server.base, "none")
        ask(ws, state, "bad")
        result(ws, state, "bad")
    assert len(calls) == 1


def test_only_matching_sample_can_be_cancelled(tmp_path, anonymous):
    server, calls, entered = anonymous
    server.hold = True
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        state = review(ws, chat, server.base, "none")
        ask(ws, state, "hold")
        assert entered.wait(5)
        revision = state["revision"]
        for name, proof in (("other", revision), ("hold", "wrong"), ("hold", revision)):
            request(ws, "speech:sample:cancel", name, session_id=chat, expected_revision=proof)
        result(ws, state, "hold", "cancelled")
        ask(ws, state, "again")
        result(ws, state, "again")
        assert len(calls) == 1


def test_key_change_and_new_read_invalidate_the_older_sample(tmp_path, endpoint, options):
    _, base, calls, _ = endpoint
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        store(ws, "tts")
        earlier = review(ws, chat, base)
        latest = review(ws, chat, base)
        ask(ws, earlier, "superseded")
        result(ws, earlier, "superseded")
        ask(ws, latest, "current", approved=False)
        result(ws, latest, "current", "declined")
        state = review(ws, chat, base)
        request(ws, "speech:credential:clear", "forget", capability="tts", provider="openai")
        frame(ws, "speech:accepted", request_id="forget")
        frame(ws, "engine")
        store(ws, "tts")
        ask(ws, state, "retired")
        result(ws, state, "retired")
        assert not calls


def test_electron_preview_remains_a_distinct_protocol(tmp_path, endpoint, options):
    _, _, calls, _ = endpoint
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        store(ws, "tts")
        request(ws, "tts:preview", "legacy", purpose="preview", voice="echo")
        preview = frame(ws, "tts:preview", request_id="legacy", purpose="preview")
        assert base64.b64decode(preview["audio"]) == SAMPLE
    (url, signed, body), = calls
    assert url == "/v1/audio/speech" and signed
    assert json.loads(body)["voice"] == "echo" and json.loads(body)["input"] == PHRASE

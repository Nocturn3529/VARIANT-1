"""Single-use speech decisions over the native host with no microphone or external services."""

import base64
from io import BytesIO
import json
import re
import wave

import pytest

from tests.host.test_host import BINARY, frame, native_session, running
from tests.integrations.test_speech import TOKENS, endpoint, options, request, store

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def read(ws, chat, label="read", ok=True):
    request(ws, "speech:settings:get", label, session_id=chat)
    reply = frame(ws, "speech:settings", request_id=label, session_id=chat, ok=ok)
    if ok:
        assert re.fullmatch("[0-9a-f]{64}", reply["revision"])
        assert not any(x in json.dumps(reply) for x in (*TOKENS.values(), "drop_path", "model_path", "env_vars"))
    else:
        assert reply["error"] and not {"voice", "revision"}.intersection(reply)
    return reply


def change(ws, receipt, label, key, value, *, ok=True, **extras):
    payload = dict(session_id=receipt["session_id"], expected_revision=receipt["revision"],
                   approved=True, key=key, value=value)
    request(ws, "speech:settings:set", label, **{**payload, **extras})
    reply = frame(ws, "speech:settings:saved", request_id=label, session_id=receipt["session_id"], ok=ok)
    assert ("error" in reply) == (not ok)
    return reply


def sample(frames=b"audio-marker" * 20, rate=16000):
    data = BytesIO()
    with wave.open(data, "wb") as wav:
        wav.setparams((1, 2, rate, 0, "NONE", "not compressed"))
        wav.writeframes(frames)
    return base64.b64encode(data.getvalue()).decode("ascii")


def transcribe(ws, receipt, label, **extras):
    payload = dict(session_id=receipt["session_id"], expected_revision=receipt["revision"],
                   approved=True, audio=sample())
    request(ws, "voice:transcribe", label, **{**payload, **extras})


def test_config_read_is_passive_and_each_edit_needs_one_fresh_confirmation(tmp_path, options, endpoint):
    path, base, calls, _ = endpoint
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        before = path.read_bytes()
        first = read(ws, chat)
        assert not first["voice"]["tts"]["available"]
        assert not calls and path.read_bytes() == before
        change(ws, first, "disabled", "auto_tts", True, ok=False)
        store(ws, "tts")
        ready = read(ws, chat)
        tts = ready["voice"]["tts"]
        assert tts["provider"] == "openai" and tts["available"]
        row = next(p for p in tts["providers"] if p["id"] == "openai")
        assert row["destination"] == base and row["configured"] and "echo" in row["voices"]
        change(ws, ready, "voice", "voice", "echo")
        change(ws, ready, "reuse", "voice", "alloy", ok=False)
        assert read(ws, chat)["voice"]["tts"]["voice"] == "echo"
        for key, value in [("speed", 1.25), ("auto_tts", True), ("auto_tts", False)]:
            change(ws, read(ws, chat), f"{key}-{value}", key, value)
        cfg = json.loads(path.read_bytes())
        assert cfg["voice"]["speed"] == 1.25 and not cfg["voice"]["auto_tts"]
        assert cfg["other_settings"] == {"unrelated": 123} and not calls
        host.shutdown()


def test_scope_and_changes_under_review(tmp_path, options, endpoint):
    path, _, calls, _ = endpoint
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as other:
        chat = native_session(ws)
        frame(other, "hello")
        read(other, chat, ok=False)
        other.send(json.dumps({"type": "chat:session:get", "id": chat}))
        frame(other, "chat:session")
        with host.ws(f"&view_role=detached_chat&view_chat_id={chat}") as pinned:
            assert native_session(pinned) == chat
            read(pinned, chat, ok=False)
        a = read(ws, chat)
        change(other, a, "stolen", "speed", 1.1, ok=False)
        change(other, read(other, chat), "other", "speed", 1.2)
        change(ws, a, "superseded", "speed", 2, ok=False)
        a = read(ws, chat)
        change(other, read(other, chat), "temporary", "speed", 1.3)
        change(other, read(other, chat), "restore", "speed", 1.2)
        change(ws, a, "superseded-even-after-restore", "speed", 2, ok=False)
        a = read(ws, chat)
        ws.send('{"type":"chat:session:new","request_id":"switch"}')
        assert frame(ws, "chat:session")["session"]["id"] != chat
        ws.send(json.dumps({"type": "chat:session:get", "id": chat}))
        frame(ws, "chat:session")
        change(ws, a, "back", "speed", 2, ok=False)
        a = read(ws, chat)
        contents = json.loads(path.read_bytes())
        contents["other_settings"]["changed"] = True
        path.write_text(json.dumps(contents))
        changed = path.read_bytes()
        change(ws, a, "on-disk", "speed", 2, ok=False)
        assert not calls and path.read_bytes() == changed
        host.shutdown()


def test_rejections_leave_configuration_and_audio_untouched(tmp_path, options, endpoint):
    path, _, calls, _ = endpoint
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        store(ws, "tts")
        original = path.read_bytes()
        for i, (key, value, extra) in enumerate([
            ("speed", 4.1, {}), ("auto_tts", "true", {}), ("speed", 1.1, {"approved": False}),
            ("tts_provider", "untrusted", {}), ("stt_provider", "groq", {}),
            ("voice", "unknown", {}), ("tts_options", {"base_url": "https://example.invalid"}, {}),
            ("voice", "echo", {"path": "/unselected"}),
        ]):
            change(ws, read(ws, chat), f"invalid-{i}", key, value, ok=False, **extra)
        assert not calls and path.read_bytes() == original
        host.shutdown()


def test_transcription_consumes_only_the_current_reviewed_recording(tmp_path, options, endpoint):
    path, _, calls, _ = endpoint
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        store(ws, "stt")
        for i, extra in enumerate([{"approved": False}, {"audio": sample(rate=10000)},
                                   {"audio": "broken"}, {"language": "x\ny"}, {"audio": sample(b"")}]):
            label = f"invalid-{i}"
            transcribe(ws, read(ws, chat), label, **extra)
            assert frame(ws, "transcript", session_id=chat, request_id=label, text="")["error"]
        assert not calls
        ready = read(ws, chat)
        transcribe(ws, ready, "one")
        assert frame(ws, "transcript", session_id=chat, request_id="one")["text"] == "Ω synthetic"
        transcribe(ws, ready, "two")
        assert frame(ws, "transcript", session_id=chat, request_id="two", text="")["error"]
        stale = read(ws, chat)
        store(ws, "tts")
        transcribe(ws, stale, "changed")
        assert frame(ws, "transcript", session_id=chat, request_id="changed", text="")["error"]
        assert len(calls) == 1 and calls[0][:2] == ("/v1/audio/transcriptions", True)
        assert b"audio-marker" in calls[0][2] and b"audio-marker" not in path.read_bytes()
        host.shutdown()


def test_cancel_reviewed_dictation_only_retires_the_named_request(tmp_path, options, endpoint):
    _, _, calls, entered = endpoint
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        store(ws, "stt")
        ready = read(ws, chat)
        transcribe(ws, ready, "hold", audio=sample(b"hold-transcription" * 10))
        assert entered.wait(5)
        request(ws, "voice:transcribe:cancel", "other", session_id=chat)
        request(ws, "voice:transcribe:cancel", "hold", session_id=chat)
        assert frame(ws, "transcript", session_id=chat, request_id="hold", text="")["cancelled"]
        transcribe(ws, ready, "retry")
        assert frame(ws, "transcript", session_id=chat, request_id="retry", text="")["error"]
        assert len(calls) == 1
        host.shutdown()

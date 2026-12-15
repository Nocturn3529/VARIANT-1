"""A reviewed dictation must not be rerouted through a previous host."""

import base64
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from speech.service import SpeechService
from tests.test_ws_oauth_lifecycle import Socket, handlers


@pytest.fixture
def speech():
    voice = SpeechService(host=None)
    voice.transcribe_task = AsyncMock()
    voice.cancel_transcription = AsyncMock()
    runtime = SimpleNamespace(voice=voice, chat=SimpleNamespace(viewed_session_id=lambda _: "chat-a"))
    srv = SimpleNamespace(require_runtime=lambda: runtime)
    session = SimpleNamespace(transcribe_task=None, transcribe_session_id="chat-a", transcribe_request_id="active")
    msg = {"type": "voice:transcribe", "session_id": "chat-a", "request_id": "sample",
           "audio": base64.b64encode(b"synthetic").decode("ascii")}
    return srv, voice, Socket(), session, msg


@pytest.mark.asyncio
@pytest.mark.parametrize("review", [
    {"expected_revision": "9" * 64, "approved": True},
    {"expected_revision": "9" * 64, "approved": False},
    {"expected_revision": None}, {"approved": False}, {"approved": True},
    {"expected_revision": "9" * 64, "audio": "a"},
])
async def test_guarded_dictation_is_refused_before_cancel_or_transcription(speech, review):
    srv, voice, sock, session, msg = speech
    await handlers()["voice:transcribe"](srv, sock, session, {**msg, **review})
    if session.transcribe_task is not None:
        await session.transcribe_task
    assert (voice.cancel_transcription.await_count, voice.transcribe_task.await_count) == (0, 0)
    assert session.transcribe_request_id == "active" and session.transcribe_task is None
    reply, = sock.sent
    assert reply["type"] == "transcript" and reply["session_id"] == "chat-a"
    assert reply["request_id"] == "sample" and reply["text"] == ""
    assert "native host" in reply["error"] and msg["audio"] not in str(reply)


@pytest.mark.asyncio
async def test_unmarked_electron_dictation_still_uses_current_chat(speech):
    srv, voice, sock, session, msg = speech
    handler = handlers()["voice:transcribe"]
    await handler(srv, sock, session, {**msg, "session_id": "other"})
    assert sock.sent[0]["error"] == "chat changed before transcription started"
    voice.cancel_transcription.assert_not_called()
    voice.transcribe_task.assert_not_called()
    await handler(srv, sock, session, {**msg, "request_id": "electron", "language": "en"})
    await session.transcribe_task
    voice.cancel_transcription.assert_awaited_once_with(sock, session)
    voice.transcribe_task.assert_awaited_once_with(
        sock, session, b"synthetic", "en", request_id="electron", session_id="chat-a",
    )

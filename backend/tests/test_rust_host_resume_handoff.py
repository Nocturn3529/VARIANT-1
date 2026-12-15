"""A legacy request to resume cannot become a fresh paid model call after host handoff."""

import json

import pytest

from agent_engine.snapshot_utils import is_resume_request
from tests.test_rust_host import BINARY, frame, native_session, provider, running, submit
from tests.test_rust_host_input import send
from tests.test_rust_host_legacy_interruption import immutable, interrupted
from tests.test_rust_host_legacy_reply import transcript
from tests.test_rust_host_profile_handoff import review
from tests.test_rust_host_reply_recovery import read_task

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def response(ws, ticket):
    while True:
        event = json.loads(ws.recv(timeout=12))
        if event.get("ticket_id") == ticket and event["type"] in ("start", "chat:rejected"):
            if event["type"] == "start":
                frame(ws, "run:settled", run_id=event["run_id"])
            return event


def test_interrupted_python_resume_is_not_a_new_submission(tmp_path, provider):
    sid, _ = interrupted(tmp_path, provider)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        review(ws, sid, 1)
        host.shutdown()
    before = transcript(tmp_path), immutable(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        assert read_task(ws, sid) is None
        send(ws, sid, "chat", "explicit", text="", ticket_id="explicit", resume=True)
        frame(ws, "chat:rejected", request_id="explicit", error="resume_unavailable")
        for num, utterance in enumerate([
            "continue", "PLEASE resume the previous task!", "task:resume", "  Ok continue task...  ",
            "Hey RESUME?", "plz Continue   the task", "pls resume previous task",
        ]):
            assert is_resume_request(utterance)
            ticket = f"resume-{num}"
            submit(ws, sid, ticket, utterance)
            reply = response(ws, ticket)
            assert len(provider.calls) == 1
            assert reply["type"] == "chat:rejected" and reply["error"] == "legacy_resume_requires_python"
            assert reply["request_id"] == ticket and "previous app" in reply["text"]
            assert "usual profile" in reply["text"] and "history and receipts" in reply["text"]
        host.shutdown()
    assert (transcript(tmp_path), immutable(tmp_path)) == before
    with running(tmp_path, mode="adapter") as host, host.ws() as ws:
        notice = frame(ws, "hello")["orphaned_task"]
        assert notice["session_id"] == sid and notice["goal"] == "hold"
        host.shutdown()
    assert len(provider.calls) == 1


def test_explicit_followup_supersedes_the_interruption_and_releases_the_shortcut(tmp_path, provider):
    sid, _ = interrupted(tmp_path, provider)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        review(ws, sid, 1)
        text = "Continue writing a new summary."
        assert not is_resume_request(text)
        submit(ws, sid, "new", text)
        assert response(ws, "new")["type"] == "start"
        submit(ws, sid, "free", "continue")
        assert response(ws, "free")["type"] == "start"
        host.shutdown()
    assert len(provider.calls) == 3
    assert [text for role, text in transcript(tmp_path) if role == "user"] == [
        "Continue writing a new summary.", "continue",
    ]


def test_shortcut_remains_plain_text_in_a_fresh_native_chat(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "plain", "continue")
        assert response(ws, "plain")["type"] == "start"
        host.shutdown()
    assert len(provider.calls) == 1

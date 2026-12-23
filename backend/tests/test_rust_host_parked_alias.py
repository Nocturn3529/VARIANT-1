"""A parked chat input stays an ordinary message across application changes."""

import json

import pytest

from tests.test_rust_host import BINARY, frame, native_session, provider, running, submit
from tests.test_rust_host_catalog_first_use import approve, setup
from tests.test_rust_host_input import fence, send
from tests.test_rust_host_input_handoff import queue
from tests.test_rust_host_profile_handoff import open_profile

pytestmark = pytest.mark.skipif(not BINARY, reason="requires a native host executable")


def parked(profile, provider, text):
    with running(profile, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "holding", "hold")
        start = frame(ws, "start", ticket_id="holding")
        try:
            assert provider.hold.wait(5)
            send(ws, sid, "chat", "later", ticket_id="parked", text=text,
                 delivery="follow_up", **fence(start))
            frame(ws, "chat:queued", ticket_id="parked")
            send(ws, sid, "cancel", "stop", **fence(start))
            frame(ws, "run:settled", status="cancelled")
        finally:
            provider.release.set()
        assert queue(ws, sid)["items"][0]["state"] == "parked"
        host.shutdown()
    return sid


@pytest.mark.parametrize("text", ["continue", "Please resume the previous task!"])
def test_a_parked_message_does_not_resume_a_different_turn(tmp_path, provider, monkeypatch, text):
    sid = parked(tmp_path, provider, text)
    with open_profile(tmp_path, "adapter", monkeypatch) as (ws, session):
        assert session["id"] == sid
        pending = queue(ws, sid)
        fields = {"ticket_id": "parked", "expected_revision": pending["revision"]}
        assert pending["items"][0]["text"] == text
        review = setup(ws, sid)
        send(ws, sid, "chat", "no-state", ticket_id="direct", text=text)
        frame(ws, "chat:rejected", ticket_id="direct", error="native_handoff_required")
        send(ws, sid, "chat:queue:continue", "before", **fields)
        early = frame(ws, "chat:queue_result", request_id="before")
        assert not early["accepted"] and early["error"] == "native_handoff_required"
        assert queue(ws, sid) == pending
        approve(ws, review)
        assert queue(ws, sid) == pending and len(provider.calls) == 1
        send(ws, sid, "chat:queue:continue", "after", **fields)
        frame(ws, "chat:queue_result", request_id="after", accepted=True)
        start = frame(ws, "start", ticket_id="parked")
        done = frame(ws, "done", run_id=start["run_id"])
        assert done.get("durable") and done["text"] == "Answer from test-A", done.get("text")
        frame(ws, "run:settled", run_id=start["run_id"], status="ok")
        assert not queue(ws, sid)["items"]
        assert len(provider.calls) == 2
        latest = [m["content"] for m in provider.calls[-1]["messages"] if m["role"] == "user"][-1]
        assert text in latest.splitlines()


def test_a_known_terminal_snapshot_still_allows_explicit_previous_host_recovery(tmp_path, provider, monkeypatch):
    from tests.test_rust_host_catalog_controls import catalog, control
    from tests.test_rust_host_legacy_reply import saved, transcript

    provider.tool = {"category": "build", "code": "x = 42"}
    with open_profile(tmp_path, "adapter", monkeypatch) as (ws, session):
        sid = session["id"]
        submit(ws, sid, "prior", "activate a category")
        frame(ws, "run:settled", status="ok")
    provider.tool = None
    assert len(provider.calls) == 2
    provider.calls.clear()
    assert saved(tmp_path, provider)[0] == sid
    with open_profile(tmp_path, "native", monkeypatch) as (ws, session):
        assert session["id"] == sid
        before = catalog(ws)
        assert before["rebase_required"] is True
        control(ws, sid, before, "rebase", ok=True, expected_rebase_reason=before["rebase_hint"]["reason"])
    with open_profile(tmp_path, "adapter", monkeypatch) as (ws, session):
        assert session["id"] == sid
        send(ws, sid, "chat:runtime:get", "review", id=sid)
        runtime = frame(ws, "chat:runtime", request_id="review")["runtime"]
        assert runtime.get("native_handoff_required")
        send(ws, sid, "chat", "blocked", ticket_id="unrelated", text="an unrelated message")
        frame(ws, "chat:rejected", ticket_id="unrelated", error="native_handoff_required")
        send(ws, sid, "chat", "prior-review", resume=True, text="")
        frame(ws, "chat:rejected", request_id="prior-review", error="native_handoff_required")
        review = runtime["native_handoff"]
        assert review["required"] and review["recoverable"] and review["catalog_release_id"]
        ws.send(json.dumps({
            "type": "chat:runtime:action", "request_id": "choose", "action": "recover_native_handoff",
            "id": sid, "confirm": True, "expected_native_clear_nonce": review["clear_nonce"],
            "expected_release_id": review["catalog_release_id"], "expected_runtime_version": review["runtime_version"],
        }))
        frame(ws, "chat:runtime:action:done", request_id="choose")
        assert len(transcript(tmp_path)) == 2 and len(provider.calls) == 1
        send(ws, sid, "chat", "recover", resume=True, text="")
        done = frame(ws, "done")
        assert done.get("durable") and done["text"] == "Answer from test-A", done.get("text")
    assert len(provider.calls) == 1
    assert len(transcript(tmp_path)) == 4
    assert transcript(tmp_path)[-2:] == [("user", "answer once Ω"), ("assistant", "Answer from test-A")]

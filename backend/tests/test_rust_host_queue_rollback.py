"""Keep native ticket ownership on an interrupted rollback through the Python host."""

from threading import Event

import pytest

from session_runtime import SessionRuntimeRepository
from tests.test_rust_host import BINARY, frame, native_session, provider, running, submit
from tests.test_rust_host_input import fence, queue, send
from tests.test_rust_host_input_handoff import DB, queue as snapshot
from tests.test_rust_host_profile_handoff import open_profile

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def interrupt(profile, provider):
    requested = Event()
    release = Event()

    def observe(user):
        if user == "started":
            requested.set()
            release.wait(12)

    provider.tool = observe
    with running(profile, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "root", "hold")
        start = frame(ws, "start")
        try:
            assert provider.hold.wait(5)
            queue(ws, sid, start, "started", "follow_up")
            send(ws, sid, "cancel", "stop", **fence(start))
            frame(ws, "run:settled", status="cancelled")
        finally:
            provider.release.set()
        observed = snapshot(ws, sid)
        send(ws, sid, "chat:queue:continue", "continue", ticket_id="started",
             expected_revision=observed["revision"])
        frame(ws, "chat:queue_result", accepted=True)
        active = frame(ws, "start", ticket_id="started")
        try:
            assert requested.wait(5)
            queue(ws, sid, active, "still-waiting", "steer")
            host.proc.kill()
            assert host.proc.wait(timeout=12) != 0
        finally:
            release.set()
    return sid


def test_rollback_does_not_settle_or_replay_a_native_request(tmp_path, provider, monkeypatch):
    sid = interrupt(tmp_path, provider)
    ledger = SessionRuntimeRepository(str(tmp_path / DB))
    active = ledger.get_ticket("started")
    assert active.state == "running" and active.proof["root"]
    assert active.transcript_committed_at and active.proof["native_ledger"]
    for _ in range(2):
        with open_profile(tmp_path, "adapter", monkeypatch) as (ws, session):
            assert session["id"] == sid
            waiting = snapshot(ws, sid)
            assert ledger.get_ticket("started") == active
            assert [(t["ticket_id"], t["state"]) for t in waiting["items"]] == [("still-waiting", "parked")]
            assert len(provider.calls) == 2
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        after = ledger.get_ticket("started")
        assert after.state == "completed" and after.error == "interrupted_before_settlement"
        assert after.proof == active.proof
        updated = snapshot(ws, sid)
        assert updated["revision"] > waiting["revision"] and updated["items"] == waiting["items"]
        assert len(provider.calls) == 2
        host.shutdown()

"""Reply review is only valid during continuous ownership of the current chat."""

from contextlib import closing
import json
import sqlite3

import pytest

from tests.host.test_host import BINARY, frame, native_session, provider, running
from tests.chat.test_continuity import new_chat
from tests.chat.test_reply_recovery import FIELDS, TRANSCRIPT, interrupt, interrupted_host, read_task, resume
from tests.host.test_windows import control, moved, open_window, pinned, read

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def decision(ws, notice, req):
    ws.send(json.dumps({"type": "chat", "text": "", "resume": True, "client_id": "owner",
                        "request_id": req, "confirmed": True, **{k: notice[k] for k in FIELDS}}))
    while True:
        reply = json.loads(ws.recv(timeout=5))
        if reply.get("request_id") == req:
            return reply


def transcript(profile):
    with closing(sqlite3.connect(profile / TRANSCRIPT)) as db:
        return list(db.execute("SELECT role,content_text FROM conversation_node ORDER BY created_at,rowid"))


@pytest.mark.parametrize("phase", ["awaiting_transcript", "awaiting_settlement"])
@pytest.mark.parametrize("disconnect", [True, False])
def test_returning_to_main_does_not_revive_an_earlier_review(tmp_path, provider, phase, disconnect):
    with interrupted_host(tmp_path, phase) as host, host.ws() as ws:
        sid = native_session(ws)
        interrupt(ws, sid)
        host.shutdown()
    before = transcript(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as main, host.ws() as other:
        assert native_session(main) == native_session(other) == sid
        notice = read_task(main, sid)
        second = read_task(other, sid)
        assert notice and second and notice["checkpoint_id"] != second["checkpoint_id"]
        with host.ws(pinned(sid, view_handoff=1)) as window:
            key = open_window(window, sid)
            moved(main, window, sid, key)
            if not disconnect:
                moved(window, main, sid, key, "return", "dock")
        if disconnect:
            frame(main, "chat:window:state", session_id=sid, state="docked")
        for client, task in [(main, notice), (other, second)]:
            rejected = decision(client, task, "stale")
            assert rejected["type"] == "chat:rejected" and rejected["error"] == "resume_unavailable"
        projected = read(other, sid, True)["messages"]
        assert [(m["role"], m["text"]) for m in projected] == before
        current = read_task(main, sid, "fresh")
        assert not control(main, sid, "detach", "expired", key)["ok"]
        neighbor = new_chat(other)
        assert neighbor != sid
        with host.ws(pinned(neighbor, view_handoff=1)) as window:
            key = open_window(window, neighbor)
            moved(other, window, neighbor, key)
            moved(window, other, neighbor, key, "return", "other-docked")
        assert resume(main, current, "save", "chat:recovered")["settled"]
        host.shutdown()
    assert len(provider.calls) == 1
    assert [role for role, _ in transcript(tmp_path)] == ["user", "assistant"]


def test_checkpoint_review_expires_after_transfer_without_running_a_cell(tmp_path, provider, monkeypatch):
    from tests.host.test_host import inventory
    from tests.chat.test_continuity import command
    from tests.tools.test_legacy_checkpoint import seed
    from tests.tools.test_restore_review import attempt, inspect, restore

    sid, marker = seed(tmp_path, provider, monkeypatch)
    with running(tmp_path, mode="native") as host, host.ws() as main:
        assert native_session(main) == sid
        attempt(main, sid, provider, marker)
        calls = len(provider.calls)
        ref = command(main, sid, "continuity.get")["restore_candidate"]["capsule_ref"]
        old = inspect(main, sid, ref)
        with host.ws(pinned(sid, view_handoff=1)) as window:
            key = open_window(window, sid)
            moved(main, window, sid, key)
            moved(window, main, sid, key, "return", "back")
        restore(main, sid, old, rejects="checkpoint_review_stale")
        assert not inventory(main)
        fresh = inspect(main, sid, ref)
        assert restore(main, sid, fresh)["restored_count"] > 0
        assert marker.read_text() == "x" and len(provider.calls) == calls
        host.shutdown()

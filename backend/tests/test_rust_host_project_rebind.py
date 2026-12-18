"""Project reassignment on a disposable desktop profile after a host change."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import json
import os
from pathlib import Path
import shutil
import sqlite3
import sys
from unittest.mock import AsyncMock, Mock
import uuid

import pytest

from tests.test_rust_host import (
    BINARY, execution, frame, loopback_provider, native_session, provider, running, submit,
)
from tests.test_rust_host_electron_profile import desktop, selected
from tests.test_rust_host_input import fence, queue, send
from tests.test_rust_host_input_handoff import queue as pending
from tests.test_rust_host_plugin_review import decide, inactive, review, saved
from tests.test_rust_host_profile_check import snapshot
from tests.test_rust_host_profile_transition import check_chat
from tests.test_rust_host_release_handoff import current, python_chat, trial_chat, turn
from tests.test_rust_host_windows import moved, open_window, pinned


needs_host = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
FOREIGN = "/synthetic/source" if os.name == "nt" else r"D:\synthetic\source"
UNC = "/synthetic/mount" if os.name == "nt" else r"\\synthetic.invalid\share\workspace"
DB = "data/conversations/conversations.sqlite3"


def choose(ws, chat, root, **options):
    key = str(uuid.uuid4())
    ws.send(json.dumps({"type": "chat:project:set", "chat_id": chat, "request_id": key,
                        "root": str(root) if root is not None else None, **options}))
    return frame(ws, "chat:project:result", chat_id=chat, request_id=key)


def recorded(profile, sid, *, root=None, legacy=False):
    target = profile / DB
    assert target.is_file()
    with closing(sqlite3.connect(target)) as conn, conn:
        state = json.loads(conn.execute(
            "SELECT state_json FROM conversation_session_state WHERE runtime_chat_id=?", (sid,)
        ).fetchone()[0])
        if root is not None:
            state["project"] = {"root": root, "name": "hidden-label"}
        if legacy:
            del state["project_revision"]
        if root is not None or legacy:
            conn.execute("UPDATE conversation_session_state SET state_json=? WHERE runtime_chat_id=?",
                         (json.dumps(state), sid))
        return state


def seed(profile, root=FOREIGN, *, legacy=False):
    with running(profile, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        assert choose(ws, sid, profile)["ok"]
        host.shutdown()
    recorded(profile, sid, root=root, legacy=legacy)
    return sid


def foreign(item, sid, revision):
    assert item["id"] == sid and item["project"] is None
    assert item["project_rebind_required"] is True and item["project_revision"] == revision
    assert "hidden-label" not in json.dumps(item)


@needs_host
def test_project_survives_moving_a_python_chat_and_returning_to_python(tmp_path):
    app = Path(BINARY)
    source = desktop(tmp_path / "Previous Ω")
    trial = tmp_path / "Copy 東京"
    replacement = tmp_path / "New project 東京"
    replacement.mkdir()
    sentinel = replacement / "a.txt"
    sentinel.write_bytes(b"untouched")
    with loopback_provider(tmp_path) as provider:
        shutil.copytree(tmp_path / "config", source / "config")
        with python_chat(source) as (ws, seen):
            sid = seen["id"]
            assert choose(ws, sid, source)["ok"]
            turn(ws, sid, "seed-chat", "Saved chat Ω")
        recorded(source, sid, root=FOREIGN)
        expected = snapshot(source)
        selected(app, source, "copy", trial)
        selected(app, source, "check", "--verify-copy", trial, "--verify-upgrade")
        with trial_chat(trial, app, None) as (ws, seen):
            check_chat(seen, sid, ["Saved chat Ω"])
            foreign(seen, sid, 1)
            ws.send('{"type":"chat:sessions"}')
            item = next(row for row in frame(ws, "chat:sessions")["items"] if row["id"] == sid)
            foreign(item, sid, 1)
            result = execution(ws, sid, "process:start", command=[sys.executable, "-I", "-c", "pass"],
                               outcome="rejected")
            assert result["reason_code"] == "execution_project_unavailable"
            assert not choose(ws, sid, replacement)["ok"]
            accepted = choose(ws, sid, replacement, expected_project_revision=1)
            assert accepted["ok"] and accepted["project_revision"] == 2
            assert Path(accepted["project"]["root"]).samefile(replacement)
            assert not choose(ws, sid, trial, expected_project_revision=1)["ok"]
        with python_chat(trial) as (ws, seen):
            check_chat(seen, sid, ["Saved chat Ω"])
            assert seen["project_revision"] == 2 and Path(seen["project"]["root"]).samefile(replacement)
            for revision in (1, 2, None):
                assert not choose(ws, sid, trial, expected_project_revision=revision)["ok"]
        assert Path(recorded(trial, sid)["project"]["root"]).samefile(replacement)
        assert snapshot(source) == expected and len(provider.calls) == 1
        assert sentinel.read_bytes() == b"untouched"


@needs_host
def test_unavailable_or_legacy_native_folders_still_use_ordinary_selection(tmp_path):
    original = tmp_path / "old"
    original.mkdir()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        assert choose(ws, sid, original)["ok"]
        host.shutdown()
    original.rmdir()
    recorded(tmp_path, sid, legacy=True)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        session = current(ws)
        assert not session.get("project_rebind_required") and session["project_revision"] == 0
        assert not choose(ws, sid, tmp_path, expected_project_revision=0)["ok"]
        assert choose(ws, sid, tmp_path)["project_revision"] == 1
        host.shutdown()


@needs_host
def test_rebind_is_only_for_the_current_main_window_and_the_exact_foreign_revision(tmp_path):
    sid = seed(tmp_path, UNC, legacy=True)
    inactive(tmp_path)
    a, b = tmp_path / "project A", tmp_path / "project B"
    a.mkdir()
    b.mkdir()
    with running(tmp_path, mode="native") as host, host.ws() as main:
        foreign(current(main), sid, 0)
        for revision in [None, True, False, "0", 1, -1, 0.0]:
            assert not choose(main, sid, a, expected_project_revision=revision)["ok"]
        for root in [None, "", "folder", "C:relative", FOREIGN, UNC, str(a) + "/../project B",
                     "/missing\0folder", str(tmp_path / "absent"), str(tmp_path / DB)]:
            assert not choose(main, sid, root, expected_project_revision=0)["ok"]
        assert not choose(main, sid, a, expected_project_revision=0, approved=False)["ok"]
        if os.name != "nt":
            link = tmp_path / "alias"
            link.symlink_to(a, target_is_directory=True)
            assert not choose(main, sid, link, expected_project_revision=0)["ok"]
        with host.ws(pinned(sid, view_handoff=1)) as child:
            token = open_window(child, sid)
            moved(main, child, sid, token)
            for ws in (child, main):
                assert not choose(ws, sid, a, expected_project_revision=0)["ok"]
            moved(main, child, sid, token, "return", "returned")
        with host.ws() as other, ThreadPoolExecutor(max_workers=2) as pool:
            foreign(current(other), sid, 0)
            before = saved(tmp_path)
            old = [review(conn, sid) for conn in (main, other)]
            decisions = [pool.submit(choose, conn, sid, path, expected_project_revision=0)
                         for conn, path in [(main, a), (other, b)]]
            replies = [job.result() for job in decisions]
            assert sorted(reply["ok"] for reply in replies) == [False, True]
            target = a if replies[0]["ok"] else b
            assert not choose(other, sid, a, expected_project_revision=0)["ok"]
            assert not choose(main, sid, b, expected_project_revision=1)["ok"]
            for conn, proof in zip((main, other), old):
                decide(conn, sid, proof, "old", approved=False, reject=True)
            decide(main, sid, review(main, sid, "current"), "decline", approved=False)
            assert saved(tmp_path) == before
        host.shutdown()
    result = recorded(tmp_path, sid)
    assert result["project_revision"] == 1 and Path(result["project"]["root"]).samefile(target)


@needs_host
def test_active_turn_then_parked_input_must_be_resolved_first(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        assert choose(ws, sid, tmp_path)["project_revision"] == 1
        submit(ws, sid, "held", "hold")
        start = frame(ws, "start", ticket_id="held")
        try:
            assert provider.hold.wait(5)
            blocked = choose(ws, sid, tmp_path, expected_project_revision=1)
            assert not blocked["ok"] and blocked["error"]["code"] == "session_busy"
            queue(ws, sid, start, "next", "follow_up")
            send(ws, sid, "cancel", "stop", **fence(start))
            frame(ws, "run:settled", status="cancelled")
        finally:
            provider.release.set()
        parked = pending(ws, sid)
        assert [item["state"] for item in parked["items"]] == ["parked"]
        host.shutdown()
    recorded(tmp_path, sid, root=FOREIGN)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        foreign(current(ws), sid, 1)
        parked = pending(ws, sid)
        assert [item["state"] for item in parked["items"]] == ["parked"]
        blocked = choose(ws, sid, tmp_path, expected_project_revision=1)
        assert not blocked["ok"] and blocked["error"]["code"] == "session_busy"
        assert pending(ws, sid)["items"] == parked["items"]
        send(ws, sid, "chat:queue:remove", "remove", ticket_id="next", expected_revision=parked["revision"])
        frame(ws, "chat:queue_result", request_id="remove", accepted=True)
        submit(ws, sid, "no-project", "no new route")
        frame(ws, "chat:rejected", ticket_id="no-project")
        assert len(provider.calls) == 1
        assert choose(ws, sid, tmp_path, expected_project_revision=1)["ok"]
        assert len(provider.calls) == 1
        host.shutdown()


@needs_host
def test_corrupt_binding_cannot_use_reassignment(tmp_path):
    sid = seed(tmp_path, "relative")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        session = current(ws)
        assert session["id"] == sid and not session.get("project_rebind_required")
        assert not choose(ws, sid, tmp_path, expected_project_revision=1)["ok"]
        assert not choose(ws, sid, tmp_path)["ok"]
        host.shutdown()
    assert recorded(tmp_path, sid)["project"]["root"] == "relative"


@pytest.mark.asyncio
async def test_python_rejects_old_reviews_without_using_the_saved_project():
    import ws_chat_sessions

    handlers = {}

    def on(*names):
        def register(handler):
            handlers.update(dict.fromkeys(names, handler))
            return handler
        return register

    ws_chat_sessions.register(on)
    save = handlers["chat:project:set"]
    socket, host = AsyncMock(), Mock()
    host.hub.broadcast = AsyncMock()
    message = {"type": "chat:project:set", "chat_id": "chat1", "request_id": "selection",
               "root": "/synthetic/replacement"}
    sessions = host.require_runtime.return_value.sessions
    sessions.set_project_snapshot.return_value = {"project_revision": 2}
    for value in (1, 0, None):
        await save(host, socket, None, {**message, "expected_project_revision": value})
        reply = socket.send_json.await_args.args[0]
        assert reply["type"] == "chat:project:result" and reply["request_id"] == "selection"
        assert reply["ok"] is False and reply["error"]["code"] == "project_review_stale"
        host.require_runtime.assert_not_called()
        host.hub.broadcast.assert_not_called()

    await save(host, socket, None, message)
    sessions.set_project_snapshot.assert_called_once_with("chat1", message["root"])
    assert socket.send_json.await_args.args[0]["ok"] is True
    host.hub.broadcast.assert_awaited_once()

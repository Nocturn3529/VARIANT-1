"""Native deletion against disposable chats, projects, stores and local workers."""

import json
import sqlite3
from contextlib import closing

import psutil
import pytest

from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit
from tests.test_rust_host_context import context
from tests.test_rust_host_input import queue, send

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def delete(ws, sid, request="delete"):
    send(ws, sid, "chat:session:delete", request, id=sid)
    return frame(ws, "chat:session:deleted", request_id=request, id=sid)


def clean(profile, *sessions):
    store = profile / "data/conversations/conversations.sqlite3"
    ledger = profile / "data/astb/kernel-cells.sqlite3"
    assert store.is_file() and ledger.is_file()
    with closing(sqlite3.connect(store)) as db, closing(sqlite3.connect(ledger)) as kernels:
        assert not db.execute("SELECT count(*) FROM conversation_owner_cleanup").fetchone()[0]
        rows = kernels.execute("SELECT chat_id FROM kernel_chat_tombstone WHERE completed_at IS NOT NULL").fetchall()
        assert {key for key, in rows} == set(sessions)


def test_delete_retires_chat_and_only_its_worker_and_preserves_project(tmp_path, provider):
    folder = tmp_path / "work Δ"
    folder.mkdir()
    marker = folder / "keep.txt"
    marker.write_text("project content")
    provider.tool = {"code": "import os; print(os.getpid())"}
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        first = native_session(ws)
        send(ws, first, "chat:project:set", "set", chat_id=first, root=str(folder))
        frame(ws, "chat:project:result", ok=True)
        submit(ws, first, "a", "from A")
        finish(ws, first, "a")
        first_pid = int(json.loads(provider.calls[-1]["messages"][-1]["content"])["text"])
        view = context(ws, first, "capture")
        ws.send('{"type":"chat:session:new","request_id":"other"}')
        second = frame(ws, "chat:session")["session"]["id"]
        submit(ws, second, "b", "from B")
        finish(ws, second, "b")
        second_pid = int(json.loads(provider.calls[-1]["messages"][-1]["content"])["text"])
        assert first != second and first_pid != second_pid
        with host.ws(f"&view_role=detached_chat&view_chat_id={first}") as dock:
            frame(dock, "hello")
            send(dock, first, "chat:session:delete", "denied", id=first)
            frame(dock, "chat:session:error", request_id="denied")
            send(ws, second, "chat:session:delete", "wrong", id=first)
            frame(ws, "chat:session:error", request_id="wrong")
            assert psutil.pid_exists(first_pid)
            assert not delete(ws, first)["cleanup_pending"]
            frame(dock, "chat:session:deleted", id=first)
        assert frame(ws, "chat:sessions")["active_id"] == second
        assert frame(ws, "chat:session")["session"]["id"] == second
        assert not psutil.pid_exists(first_pid) and psutil.pid_exists(second_pid)
        context(ws, second, "read", False, view_id=view["view_id"])
        submit(ws, first, "stale", "retired")
        frame(ws, "chat:rejected", ticket_id="stale")
        send(ws, first, "chat:session:delete", "again", id=first)
        frame(ws, "chat:session:error", request_id="again")
        assert marker.read_text() == "project content"
        host.shutdown()
    clean(tmp_path, first)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == second
        send(ws, first, "chat:session:get", "old", id=first)
        frame(ws, "chat:session:error", session_id=first)
        assert marker.read_text() == "project content"
        assert len(provider.calls) == 4
        host.shutdown()


def test_delete_running_chat_cancels_and_never_replays_queued_turn(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "root", "hold")
        start = frame(ws, "start")
        assert provider.hold.wait(4)
        queue(ws, sid, start, "not delivered", "follow_up")
        assert not delete(ws, sid)["cleanup_pending"]
        provider.release.set()
        fallback = frame(ws, "chat:session")["session"]
        assert fallback["id"] != sid and not fallback["messages"]
        assert fallback["model_route"]["model"] == "test-A"
        host.shutdown()
    clean(tmp_path, sid)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == fallback["id"]
        assert len(provider.calls) == 1
        host.shutdown()


def test_delete_recovers_interrupted_cleanup_before_serving_other_chats(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        first = native_session(ws)
        submit(ws, first, "one", "call once")
        finish(ws, first, "one")
        ws.send('{"type":"chat:session:new","request_id":"other"}')
        second = frame(ws, "chat:session")["session"]["id"]
        host.shutdown()
    # Recreate the durable boundary between the conversation transaction and cleanup.
    path = tmp_path / "data/conversations/conversations.sqlite3"
    with closing(sqlite3.connect(path)) as db:
        conv, branch = db.execute("SELECT conversation_id,branch_id FROM conversation_branch WHERE runtime_chat_id=?", (first,)).fetchone()
        db.execute("UPDATE conversation SET tombstoned_at=1 WHERE conversation_id=?", (conv,))
        db.execute("UPDATE conversation_branch SET tombstoned_at=1 WHERE branch_id=?", (branch,))
        db.execute("CREATE TABLE IF NOT EXISTS conversation_owner_cleanup(runtime_chat_id TEXT PRIMARY KEY NOT NULL, conversation_id TEXT NOT NULL, branch_id TEXT NOT NULL UNIQUE, tombstoned_at REAL NOT NULL)")
        db.execute("INSERT INTO conversation_owner_cleanup VALUES(?,?,?,1)", (first, conv, branch))
        db.commit()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == second
        submit(ws, first, "one", "call once")
        frame(ws, "chat:rejected", ticket_id="one")
        assert len(provider.calls) == 1
        host.shutdown()
    clean(tmp_path, first)


def test_parent_deletion_cancels_assigned_child_and_clears_child_authority(tmp_path, provider):
    provider.tool = lambda user: None if user == "hold" else {
        "category":"operate", "code": (
            "from pathlib import Path\n"
            "child = children.spawn(task='hold')\n"
            "Path('child-id').write_text(child.inspect()['child_chat_id'])\n"
        ),
    }
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "root", "delegate")
        finish(ws, sid, "root")
        assert provider.hold.wait(5)
        child = (tmp_path / "child-id").read_text()
        assert child.startswith("childchat_")
        delete(ws, sid)
        replacement = frame(ws, "chat:session")["session"]["id"]
        assert replacement != sid
        provider.release.set()
        assert context(ws, replacement, "children")["items"] == []
        host.shutdown()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == replacement
        assert len(provider.calls) == 3
        host.shutdown()
    clean(tmp_path, sid, child)
    with closing(sqlite3.connect(tmp_path / "data/work/work.sqlite3")) as work:
        assert work.execute("SELECT count(*) FROM runtime_child WHERE parent_chat_id=? AND assignment='{}'", (sid,)).fetchone() == (1,)
        assert work.execute("SELECT count(*) FROM work_retired_chat WHERE chat_id IN (?,?)", (sid, child)).fetchone() == (2,)
        status, cancelled = work.execute("SELECT status,cancel_requested FROM work_job WHERE kind='child.execute.v1' AND chat_id=?", (sid,)).fetchone()
        assert cancelled == 1 and status in ("cancelled", "unknown_effect")

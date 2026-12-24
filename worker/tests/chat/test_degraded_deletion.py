"""Deleting a chat must retire its processes even if optional cleanup needs a retry."""

import json
import sqlite3
import sys
import time
from contextlib import closing

import psutil
import pytest

from tests.host.test_host import (
    BINARY, execution, finish, frame, native_session, provider, register_browser, running, submit,
)
from tests.browser.test_browser_history import JOURNAL, run
from tests.chat.test_deletion import clean, delete
from tests.chat.test_input import send

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


def kernel(ws, sid, ticket, provider):
    submit(ws, sid, ticket, "identify this chat")
    finish(ws, sid, ticket)
    return psutil.Process(int(json.loads(provider.calls[-1]["messages"][-1]["content"])["text"]))


def test_live_journal_repair_drains_restarted_and_new_deletions_together(tmp_path, provider):
    journal = tmp_path / JOURNAL
    store = tmp_path / "data/conversations/conversations.sqlite3"
    read = "print(browser.read().operation_id)"
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as browser:
        first = native_session(ws)
        register_browser(browser)
        removed, _ = run(ws, browser, first, provider, "initial", read)
        ws.send('{"type":"chat:session:new","request_id":"second"}')
        second = frame(ws, "chat:session")["session"]["id"]
        ws.send('{"type":"chat:session:new","request_id":"keep"}')
        kept = frame(ws, "chat:session")["session"]["id"]
        retained, _ = run(ws, browser, kept, provider, "retained", read)
        assert removed and retained and removed != retained
        host.shutdown()

    key = journal.with_name("profile.key")
    held = key.with_name("withheld")
    key.rename(held)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == kept
        assert delete(ws, first)["cleanup_pending"] is True
        host.shutdown()
    with closing(sqlite3.connect(store)) as db:
        assert db.execute("SELECT runtime_chat_id FROM conversation_owner_cleanup").fetchall() == [(first,)]
        original = db.execute(
            "SELECT version,tombstoned_at FROM conversation_branch WHERE runtime_chat_id=?", (first,)
        ).fetchone()
        assert original[1] is not None

    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as browser:
        assert native_session(ws) == kept
        register_browser(browser)
        assert delete(ws, second)["cleanup_pending"] is True
        assert frame(ws, "chat:session")["session"]["id"] == kept
        assert not key.exists()
        with closing(sqlite3.connect(journal.as_uri() + "?mode=ro", uri=True)) as db:
            assert db.execute("SELECT count(*) FROM retired").fetchone() == (0,)
            held.rename(key)
            deadline = time.monotonic() + 20
            while db.execute("SELECT count(*) FROM retired").fetchone() != (2,):
                assert time.monotonic() < deadline, "pending browser cleanup did not resume"
                time.sleep(0.05)
            for table in ("operations", "events"):
                assert db.execute(f"SELECT id FROM {table}").fetchall() == [(retained,)]
        for sid in (first, second):
            send(ws, sid, "chat:session:delete", "repeat", id=sid)
            frame(ws, "chat:session:error", request_id="repeat")
        current, commands = run(ws, browser, kept, provider, "repaired", read)
        assert current and [cmd["action"] for cmd in commands] == ["read"]
        host.shutdown()
    clean(tmp_path, first, second)
    with closing(sqlite3.connect(store)) as db:
        assert db.execute(
            "SELECT version,tombstoned_at FROM conversation_branch WHERE runtime_chat_id=?", (first,)
        ).fetchone() == original


def test_missing_browser_key_does_not_strand_workers_or_erase_the_retry(tmp_path, provider):
    project = tmp_path / "kept project"
    project.mkdir()
    marker = project / "keep.txt"
    marker.write_text("untouched")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        first = native_session(ws)
        host.shutdown()
    key = (tmp_path / JOURNAL).with_name("profile.key")
    saved = key.with_name("withheld")
    key.rename(saved)
    provider.tool = {"code": "import os; print(os.getpid())"}
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == first
        send(ws, first, "chat:project:set", "choose", chat_id=first, root=str(project))
        frame(ws, "chat:project:result", ok=True)
        retired = kernel(ws, first, "a", provider)
        command = [sys.executable, "-I", "-c", "import time; time.sleep(90)"]
        process = execution(ws, first, "process:start", command=command)
        terminal = execution(ws, first, "terminal:open", argv=command, force_pipe_fallback=True)
        owned = [retired, psutil.Process(process["pid"]), psutil.Process(terminal["pid"])]
        ws.send('{"type":"chat:session:new","request_id":"other"}')
        second = frame(ws, "chat:session")["session"]["id"]
        neighbor = kernel(ws, second, "b", provider)
        assert all(child.is_running() for child in owned)
        assert delete(ws, first)["cleanup_pending"] is True
        assert not psutil.wait_procs(owned, timeout=3)[1]
        assert neighbor.is_running() and marker.read_text() == "untouched"
        assert not key.exists()
        host.shutdown()
    with closing(sqlite3.connect(tmp_path / "data/conversations/conversations.sqlite3")) as db:
        assert db.execute("SELECT runtime_chat_id FROM conversation_owner_cleanup").fetchall() == [(first,)]
    saved.rename(key)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == second
        submit(ws, first, "a", "identify this chat")
        frame(ws, "chat:rejected", ticket_id="a")
        assert len(provider.calls) == 4
        host.shutdown()
    clean(tmp_path, first)
    assert marker.read_text() == "untouched"


def test_one_child_cleanup_failure_does_not_skip_its_sibling_or_owner(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        parent = native_session(ws)
        host.shutdown()
    key = (tmp_path / JOURNAL).with_name("profile.key")
    saved = key.with_name("withheld")
    key.rename(saved)
    provider.tool = lambda user: None if user != "delegate" else {
        "category": "operate",
        "code": """
from pathlib import Path
import os
for i in range(2):
    t = children.spawn(task=f'fixture {i}', name=f'child {i}')
    assert children.wait(targets=[t], timeout_s=15)['updates']
    Path(f'child-{i}').write_text(t.inspect()['child_chat_id'])
print(os.getpid())
""",
    }
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == parent
        submit(ws, parent, "delegation", "delegate")
        finish(ws, parent, "delegation")
        children = [(tmp_path / f"child-{i}").read_text() for i in range(2)]
        assert children[0] != children[1]
        owner = psutil.Process(int(json.loads(provider.calls[-1]["messages"][-1]["content"])["text"]))
        assert delete(ws, parent)["cleanup_pending"] is True
        assert not psutil.wait_procs([owner], timeout=3)[1]
        with closing(sqlite3.connect(tmp_path / "data/astb/kernel-cells.sqlite3")) as kernels:
            rows = kernels.execute(
                "SELECT chat_id FROM kernel_chat_tombstone WHERE completed_at IS NOT NULL"
            ).fetchall()
            assert {key for key, in rows} == {parent, *children}
        host.shutdown()
    saved.rename(key)
    count = len(provider.calls)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) != parent
        host.shutdown()
    clean(tmp_path, parent, *children)
    assert len(provider.calls) == count

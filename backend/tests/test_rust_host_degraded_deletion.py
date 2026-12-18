"""Deleting a chat must retire its processes even if optional cleanup needs a retry."""

import json
import sqlite3
import sys
from contextlib import closing

import psutil
import pytest

from tests.test_rust_host import BINARY, execution, finish, frame, native_session, provider, running, submit
from tests.test_rust_host_browser_history import JOURNAL
from tests.test_rust_host_deletion import clean, delete
from tests.test_rust_host_input import send

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


def kernel(ws, sid, ticket, provider):
    submit(ws, sid, ticket, "identify this chat")
    finish(ws, sid, ticket)
    return psutil.Process(int(json.loads(provider.calls[-1]["messages"][-1]["content"])["text"]))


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

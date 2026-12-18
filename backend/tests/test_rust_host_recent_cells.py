"""A current main window may inspect cell metadata without fetching code or starting Python."""

import json
from uuid import uuid4

import psutil
import pytest

from kernel_runtime.cell_ledger import KernelCellLedgerStore
from tests.test_rust_host import BINARY, frame, inventory, native_session, provider, running
from tests.test_rust_host_continuity import execute, new_chat
from tests.test_rust_host_windows import moved, open_window, pinned, read


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
SECRET = "private-cell-material"


def recent(ws, chat, *, refused=False, **extra):
    request = uuid4().hex
    ws.send(json.dumps({"type": "kernel:recent:get", "request_id": request, "chat_id": chat, **extra}))
    result = frame(ws, "kernel:recent", request_id=request)
    assert SECRET not in json.dumps(result)
    if refused:
        assert result["ok"] is False and result["error"] and "report" not in result
        return
    assert result["ok"] is True and result["chat_id"] == chat
    report = result["report"]
    assert report["schema"] == "variant1.kernel-recent.v1"
    assert len(report["items"]) <= 20
    assert report["history_sequence"] == (report["items"][-1]["sequence"] if report["items"] else 0)
    for cell in report["items"]:
        assert set(cell) == {"sequence", "generation", "execution_count", "status", "duration_ms", "completed_at"}
    return report


def append(store, chat, i, **extra):
    generation = i // 10 + 1
    row = dict(execution_id=f"cell_{i}", chat_id=chat, run_id=SECRET, outer_tool_call_id=SECRET,
               kernel_generation=generation, workspace_revision=0, workspace_fingerprint=SECRET,
               workspace_root_ids=(SECRET,), work_scope={"chat_id": chat, "kernel_generation": generation},
               source_ref=SECRET, source_sha256="a" * 64, result_ref=SECRET, result_sha256="b" * 64,
               status="ok", execution_count=i % 10 + 1,
               started_at=20 + i, completed_at=20.125 + i, duration_ms=125, error_code=SECRET)
    return store.append(**{**row, **extra})


def test_recent_cells_merge_generations_without_opening_sources_or_other_chats(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        assert recent(ws, chat)["items"] == []
        assert not psutil.Process(host.proc.pid).children()
        host.shutdown()

    store = KernelCellLedgerStore(str(tmp_path / "data/astb/kernel-cells.sqlite3"))
    for i in range(22):
        append(store, chat, i)
    append(store, chat, 22, status=SECRET)
    append(store, "different", 23)
    append(store, chat, 24, status="unknown_effect", error_code="kernel_host_interrupted")
    saved = store.list(chat)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == chat
        report = recent(ws, chat)
        assert [row["sequence"] for row in report["items"]] == [row.sequence for row in saved[-20:]]
        assert {row["generation"] for row in report["items"]} == {1, 2, 3}
        assert report["items"][-2]["status"] == "unknown"
        assert report["items"][-1] == {"sequence": saved[-1].sequence, "generation": 3,
            "execution_count": 5, "completed_at": 44.125, "duration_ms": None, "status": "unknown_effect"}
        assert not inventory(ws) and not provider.calls
        assert not psutil.Process(host.proc.pid).children()
        assert execute(ws, provider, chat, "explicit", f"print('{SECRET}')") == SECRET
        calls = len(provider.calls)
        refreshed = recent(ws, chat)
        assert refreshed["history_sequence"] > report["history_sequence"]
        assert refreshed["items"][-1]["status"] == "ok"
        assert refreshed["items"][:-1] == report["items"][1:]
        assert len(provider.calls) == calls
        host.shutdown()
    assert store.list(chat)[:-1] == saved


@pytest.mark.parametrize("bad", [
    {"work_scope": {"chat_id": "different"}},
    {"work_scope": {"kernel_generation": 13}},
    {"work_scope": {"oversized": "a" * 65537}},
    {"duration_ms": 2**53},
    {"kernel_generation": 0},
    {"execution_count": 2**53},
], ids=["chat", "generation", "oversized", "duration", "zero", "count"])
def test_inconsistent_imported_cell_withholds_the_whole_report(tmp_path, bad):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        host.shutdown()
    store = KernelCellLedgerStore(str(tmp_path / "data/astb/kernel-cells.sqlite3"))
    append(store, chat, 1)
    append(store, chat, 2, **bad)
    before = store.list(chat)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == chat
        recent(ws, chat, refused=True)
        assert not inventory(ws)
        host.shutdown()
    assert store.list(chat) == before


def test_report_requires_current_regular_view_including_after_transfer(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as main:
        chat = frame(main, "hello", kernel_recent=True)["view_chat_id"]
        recent(main, chat, refused=True)
        read(main, chat, True)
        recent(main, chat)
        recent(main, chat, refused=True, labels=True)
        recent(main, chat, refused=True, session_id="other")
        with host.ws(pinned(chat, view_handoff=1)) as child:
            key = open_window(child, chat)
            moved(main, child, chat, key)
            recent(main, chat, refused=True)
            recent(child, chat, refused=True)
            moved(child, main, chat, key, "return", "back")
        read(main, chat, True)
        recent(main, chat)
        other = new_chat(main)
        recent(main, chat, refused=True)
        recent(main, other)
        host.shutdown()

    with running(tmp_path, mode="native-trial") as host, host.ws() as trial:
        current = frame(trial, "hello", kernel_recent=False)["view_chat_id"]
        read(trial, current, True)
        recent(trial, current, refused=True)

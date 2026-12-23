"""A current main window may inspect cell metadata without fetching code or starting Python."""

import json
from uuid import uuid4

import psutil
import pytest

from tests.host.test_host import BINARY, frame, inventory, native_session, provider, running
from tests.chat.test_continuity import execute, new_chat
from tests.host.test_windows import moved, open_window, pinned, read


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

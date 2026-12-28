"""The current window can inspect one saved turn without running it again."""

import json

import pytest

from tests.chat.test_continuity import new_chat
from tests.host.test_host import BINARY, finish, frame, native_session, provider, running, submit
from tests.host.test_windows import moved, open_window, pinned, read


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def changes(sock, chat, run, token, **extra):
    sock.send(json.dumps({"type": "chat:changes:get", "session_id": chat,
                          "run_id": run, "request_id": token, **extra}))
    return frame(sock, "chat:changes", request_id=token, run_id=run)


def unavailable(reply):
    assert reply["ok"] is False and reply["error"] == "changes_unavailable"
    assert all(key not in reply for key in ("items", "branch_id", "project_revision"))


def test_turn_changes_follow_only_the_current_owner_and_survive_restart(tmp_path, provider):
    provider.tool = {"code": "private_source = 'hidden'\nprint('report 18')\nprint('password=fixture_only')"}
    with running(tmp_path, mode="native") as host, host.ws() as main:
        hello = frame(main, "hello")
        assert hello["turn_changes_version"] == 1
        chat = hello["view_chat_id"]
        read(main, chat, True)
        submit(main, chat, "compute", "Calculate totals")
        finish(main, chat, "compute")
        session = read(main, chat, True)
        run = session["messages"][-1]["run_id"]
        report = changes(main, chat, run, "original")
        assert report["ok"] is True and report["truncated"] is False
        assert report["branch_id"] == session["branch_id"]
        assert report["project_revision"] == session["project_revision"] == 0
        cell, = report["items"]
        assert cell["kind"] == "cell" and cell["status"] == "ok"
        assert cell["verification"] == "current" and cell["sequence"] == 1
        assert "report 18" in cell["result_preview"]
        assert all(value not in json.dumps(report) for value in ("fixture_only", "private_source", str(tmp_path)))
        unavailable(changes(main, chat, run, "unexpected", path="unrequested.csv"))
        unavailable(changes(main, chat, "unknown", "wrong-run"))
        with host.ws(pinned(chat, view_handoff=1)) as window:
            key = open_window(window, chat)
            moved(main, window, chat, key)
            unavailable(changes(main, chat, run, "away"))
            assert changes(window, chat, run, "owned")["items"] == [cell]
            moved(window, main, chat, key, "return", "docked")
            assert changes(main, chat, run, "back")["items"] == [cell]
        host.shutdown()
    with running(tmp_path, mode="native") as host, host.ws() as main:
        assert native_session(main) == chat
        assert changes(main, chat, run, "reopened")["items"] == [cell]
        assert read(main, chat, True)["messages"] == session["messages"]
        other = new_chat(main)
        assert other != chat
        unavailable(changes(main, chat, run, "previous"))
        unavailable(changes(main, other, run, "wrong-chat"))
        assert len(provider.calls) == 2
        host.shutdown()


def test_turn_changes_trial_host_declines_lookup(tmp_path):
    with running(tmp_path, mode="native-trial") as host, host.ws() as ws:
        hello = frame(ws, "hello")
        assert "turn_changes_version" not in hello
        unavailable(changes(ws, hello["view_chat_id"], "unknown", "trial"))
        host.shutdown()

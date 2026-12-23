"""Explicit native Grok launch with private subprocesses and a managed test terminal."""

import json
import os
import re
import time

import psutil
import pytest

from tests.test_rust_host import BINARY, execution
from tests.test_rust_host_grok_sessions import HELPER, approve, calls, read
from tests.test_rust_host_grok_setup import CLI, confirm, grok, opened, review, status
from tests.test_rust_host_peer_updates import new_chat, request
from tests.test_rust_host_windows import moved, open_window, pinned

pytestmark = pytest.mark.skipif(not BINARY or os.name != "posix", reason="native Unix host required")


@pytest.fixture
def launcher(grok):
    (grok.base / "cli.py").write_text(
        "import sys\nif sys.argv[1]=='plugin':\n    exec(" + repr(CLI) + ")\n    sys.exit(0)\n" + HELPER
    )
    return grok


def obtain(ws, chat, rid="view", **extra):
    return request(ws, "grok:launch", chat, rid, review=True, **extra)[0]


def launch(ws, chat, row, rid="start", **extra):
    fields = dict(confirmed=True, review_id=row["review_id"], expected_profile_id=row["profile_id"])
    return request(ws, "grok:launch", chat, rid, **{**fields, **extra})[0]


def install(ws, chat):
    assert confirm(ws, chat, review(ws, chat))["ok"]


def show(ws, chat):
    row = read(ws, chat)["result"]["review"]
    return approve(ws, chat, row)["result"]["items"][0]


def wait_for(check):
    for _ in range(120):
        if check():
            return
        time.sleep(.05)
    pytest.fail("expected a terminal lifecycle transition")


@pytest.mark.parametrize("resume", [False, True])
def test_reviewed_native_launch_is_owned_isolated_and_not_replayed(launcher, resume):
    g = launcher
    with opened(g) as (host, ws, chat):
        assert status(ws, chat).get("guarded_launch") is True
        assert not obtain(ws, chat)["ok"]
        install(ws, chat)
        selection = {"session_id": show(ws, chat)["session_id"]} if resume else {}
        before = calls(g)
        row = obtain(ws, chat, **selection)["result"]["review"]
        assert row["action"] == ("resume" if resume else "new")
        assert row["schema"] == "variant1.grok-launch.v1" and row["expires_in_ms"] == 60000
        assert row["session_id"] == selection.get("session_id", "")
        assert row["title"] == ("Saved Ω" if resume else "")
        assert len(row) == 11
        assert calls(g) == before
        result = launch(ws, chat, row)
        assert result["ok"], result
        saved = result["result"]
        sid = "native-1" if resume else "created-1"
        assert saved["session_id"] == sid and saved["peer_id"] == "grok:" + sid
        assert saved["viewer_chat_id"] == chat and saved["profile_id"] == row["profile_id"]
        assert saved["status"] == "launched"
        assert re.fullmatch("grok_binding_[0-9a-f]{24}", saved["binding_id"])
        assert re.fullmatch("term_[0-9a-f]{32}", saved["terminal_id"])
        wait_for(lambda: calls(g)[-1][:2] == ["terminal",sid])
        methods = [item[0] for item in calls(g)[len(before):]]
        assert methods == ["leader","agent","initialize",*(["session/list","session/resume"] if resume else ["session/new"]),"terminal"]
        started = calls(g)
        assert not launch(ws, chat, row)["ok"]
        assert calls(g) == started
        info = execution(ws, chat, "terminal:get", terminal_id=saved["terminal_id"])
        assert info["owner"]["id"] == chat and info["pid"] == started[-1][2]
        assert info["state"] == "running"
        execution(ws, chat, "terminal:close", terminal_id=saved["terminal_id"])
        wait_for(lambda: all(not psutil.pid_exists(record[2]) for record in started))
        receipt = g.base / "profile/data/peers/grok" / saved["binding_id"] / "binding.json"
        evidence = receipt.read_bytes()
        assert json.loads(evidence)["terminal_id"] == saved["terminal_id"]
    with opened(g) as (_, ws, same):
        assert same == chat
        assert calls(g) == started
        assert not launch(ws, same, row)["ok"]
        if resume:
            show(ws, same)
        retry = obtain(ws, same, **selection)["result"]["review"]
        checked = calls(g)
        assert not launch(ws, same, retry)["ok"]
        assert calls(g) == checked and receipt.read_bytes() == evidence


@pytest.mark.parametrize("cause", ["stale", "moved", "approval", "directory", "owner", "grant", "project"])
def test_a_stale_launch_never_starts_the_agent(launcher, cause):
    g = launcher
    with opened(g) as (host, ws, chat):
        install(ws, chat)
        row = obtain(ws, chat)["result"]["review"]
        if cause == "stale":
            g.cli.write_text(g.cli.read_text() + "\n")
        if cause == "moved":
            with host.ws(pinned(chat, view_handoff=1)) as win:
                key = open_window(win, chat)
                moved(ws, win, chat, key)
                moved(win, ws, chat, key, "return", "back")
        if cause == "owner":
            with host.ws() as other:
                assert not launch(other, chat, row)["ok"]
        elif cause == "project":
            new_chat(ws, "change")
            assert not launch(ws, chat, row)["ok"]
        else:
            if cause == "grant":
                obtain(ws, chat, "refresh")
            extra = {"cwd":str(g.home)} if cause == "directory" else {}
            assert not launch(ws, chat, row, confirmed=cause != "approval", **extra)["ok"]
            assert not launch(ws, chat, row)["ok"]
        assert not calls(g)


@pytest.mark.parametrize("cause", ["unknown","dash","other","changed","mismatch","drop"])
def test_only_unchanged_session_can_be_resumed(launcher, cause):
    g = launcher
    with opened(g) as (_, ws, chat):
        install(ws, chat)
        if cause in ("dash","other"):
            (g.home / "mode").write_text(cause)
        entry = show(ws, chat)
        first = calls(g)
        proof = obtain(ws, chat, session_id="arbitrary" if cause=="unknown" else entry["session_id"])
        if cause in ("dash","other","unknown"):
            assert not proof["ok"] and calls(g) == first
            return
        (g.home / "mode").write_text(cause)
        result = launch(ws, chat, proof["result"]["review"])
        assert not result["ok"] and result["error"]["commit_state"] == "unknown"
        history = calls(g)
        events = [r[0] for r in history[len(first):]]
        assert "terminal" not in events
        assert events.count("session/resume") == (0 if cause=="changed" else 1)
        assert not launch(ws, chat, proof["result"]["review"])["ok"]
        assert calls(g) == history
        wait_for(lambda: all(not psutil.pid_exists(row[2]) for row in history))


def test_shutdown_stops_only_the_disposable_grok_processes(launcher):
    g = launcher
    with opened(g) as (host, ws, chat):
        install(ws, chat)
        proof = obtain(ws, chat)["result"]["review"]
        result = launch(ws, chat, proof)
        assert result["ok"], result
        wait_for(lambda: calls(g)[-1][0] == "terminal")
        started = calls(g)
        assert [r[0] for r in started] == ["leader", "agent", "initialize", "session/new", "terminal"]
        host.shutdown()
        wait_for(lambda: all(not psutil.pid_exists(r[2]) for r in started))

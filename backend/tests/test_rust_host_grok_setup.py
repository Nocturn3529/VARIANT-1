"""Only the main window can authorize installation of its reviewed Grok peer adapter."""

from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import sys
from types import SimpleNamespace

import pytest

from tests import test_rust_host as hosts
from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_peer_updates import new_chat, request
from tests.test_rust_host_windows import moved, open_window, pinned

pytestmark = pytest.mark.skipif(not BINARY or os.name != "posix", reason="requires a native host and Unix fixture")

CLI = r'''
import json, os, pathlib, shutil, sys
home = pathlib.Path(os.environ["GROK_HOME"])
assert pathlib.Path.cwd() == home
assert not any(key.startswith("VARIANT1_") for key in os.environ)
assert "FIXTURE_PRIVATE" not in os.environ
args = sys.argv[1:]
source = home / "plugins" / "variant1-peers"
target = home / "installed-plugins" / "variant1-peers" / "0.3.0"
with (home / "calls").open("a") as calls:
    print(json.dumps(args), file=calls)
mode = (home / "mode").read_text() if (home / "mode").exists() else ""
if args == ["plugin", "list", "--json"]:
    items = []
    if mode == "conflict":
        items = [{"name": "variant1-peers", "source": "/other", "path": "/outside"}]
    elif target.is_dir():
        item = {"name":"variant1-peers", "source":str(source), "path":str(target)}
        if mode == "escape":
            item["path"] = str(home.parent)
        items = [item]
    print(json.dumps(items))
elif args == ["plugin", "install", "--trust", str(source)]:
    shutil.copytree(source, target)
    if mode == "failure":
        sys.exit("synthetic private CLI error")
elif args == ["plugin", "enable", "variant1-peers"]:
    assert target.is_dir()
    if mode == "enable-failed":
        sys.exit("synthetic enable failed")
else:
    raise SystemExit(42)
'''


@pytest.fixture
def grok(tmp_path, monkeypatch):
    base = tmp_path.resolve()
    home = base / "Grok home Δ"
    home.mkdir(mode=0o700)
    registry = base / "peer registry"
    cli = base / "test Grok"
    body = base / "cli.py"
    body.write_text(CLI)
    cli.write_text(f'#!/bin/sh\nexec {shlex.quote(sys.executable)} -IB {shlex.quote(str(body))} "$@"\n')
    cli.chmod(0o700)
    prior = hosts.environment
    options = {"VARIANT1_RUST_PEER_DISCOVERY": str(registry), "VARIANT1_RUST_GROK_HOME": str(home),
               "VARIANT1_RUST_GROK_EXECUTABLE": str(cli), "FIXTURE_PRIVATE": "never-forward"}
    monkeypatch.setattr(hosts, "environment", lambda *args: {**prior(*args), **options})
    return SimpleNamespace(base=base, home=home, cli=cli, registry=registry, options=options,
                           source=home / "plugins/variant1-peers", calls=home / "calls",
                           target=home / "installed-plugins/variant1-peers/0.3.0")


@contextmanager
def opened(grok, name="profile", mode="native"):
    directory = grok.base / name
    directory.mkdir(exist_ok=True)
    with running(directory, mode=mode) as host, host.ws() as ws:
        yield host, ws, native_session(ws)


def invoke(ws, chat, rid, **fields):
    return request(ws, "grok:setup", chat, rid, **fields)[0]


def status(ws, chat):
    return request(ws, "grok:status", chat, "status")[0]["result"]


def review(ws, chat, rid="review"):
    result = invoke(ws, chat, rid, review=True)
    assert result["ok"], result
    return result["result"]["review"]


def confirm(ws, chat, row, rid="save", **override):
    proposal = dict(confirmed=True, review_id=row["review_id"], expected_profile_id=row["profile_id"],
                    replace_profile_id=row["previous_profile_id"])
    return invoke(ws, chat, rid, **{**proposal, **override})


def calls(grok):
    return [json.loads(line) for line in grok.calls.read_text().splitlines()] if grok.calls.exists() else []


def denied(reply):
    assert reply["ok"] is False, reply
    assert reply["error"]["commit_state"] == "not_committed"


def test_explicit_install_repair_and_profile_switch(grok):
    with opened(grok) as (_, ws, chat):
        state = status(ws, chat)
        assert state.get("guarded_setup") is True
        denied(invoke(ws, chat, "legacy"))
        first = review(ws, chat)
        assert first["schema"] == "variant1.grok-setup.v1" and first["expires_in_ms"] == 60_000
        assert re.fullmatch("[0-9a-f]{48}", first["review_id"])
        assert first["action"] == "install" and first["previous_profile_id"] == ""
        assert first["profile_id"] == state["profile_id"]
        assert first["executable"] == str(grok.cli)
        assert first["executable_sha256"] == hashlib.sha256(grok.cli.read_bytes()).hexdigest()
        assert Path(first["bridge_executable"]).samefile(BINARY)
        assert Path(first["discovery_dir"]).samefile(grok.registry)
        assert Path(first["adapter_path"]) == grok.source
        assert not calls(grok) and not grok.source.parent.exists()
        saved = confirm(ws, chat, first)
        assert saved["ok"], saved
        assert saved["result"] == {"adapter": "grok-peer-bridge", "installed": True,
                                   "profile_id": first["profile_id"], "viewer_chat_id": chat}
        denied(confirm(ws, chat, first))
        assert [args[1] for args in calls(grok)] == ["list", "install", "list", "enable"]
        for directory in (grok.source, grok.target):
            data = json.loads((directory / ".mcp.json").read_text())
            assert data == {"mcpServers": {"variant1-peers": {"command": first["bridge_executable"],
                "args": ["--peer-bridge", "--harness", "grok", "--profile-id", first["profile_id"],
                         "--discovery-dir", first["discovery_dir"]]}}}
    with opened(grok) as (_, ws, chat):
        row = review(ws, chat)
        assert row["action"] == "repair" and row["previous_profile_id"] == first["profile_id"]
        assert confirm(ws, chat, row)["ok"]
        assert [args[1] for args in calls(grok)[4:]] == ["list", "enable"]
    with opened(grok, "other") as (_, ws, chat):
        change = review(ws, chat)
        assert change["action"] == "switch" and change["previous_profile_id"] == first["profile_id"]
        assert change["profile_id"] != first["profile_id"]
        denied(confirm(ws, chat, change, replace_profile_id=""))
        assert len(calls(grok)) == 6
        assert confirm(ws, chat, review(ws, chat))["ok"]
        for directory in (grok.source, grok.target):
            assert change["profile_id"] in (directory / ".mcp.json").read_text()


@pytest.mark.parametrize("cause", ["other", "switch", "proof", "change", "stale", "tamper", "pinned", "transfer"])
def test_approval_tracks_a_single_unchanged_main_view(grok, cause):
    with opened(grok) as (host, ws, chat):
        row = review(ws, chat)
        if cause in {"other", "pinned"}:
            query = f"&view_role=detached_chat&view_chat_id={chat}" if cause == "pinned" else ""
            with host.ws(query) as other:
                frame(other, "hello")
                denied(confirm(other, chat, row))
                if query:
                    denied(invoke(other, chat, "forbidden", review=True))
        else:
            if cause == "transfer":
                with host.ws(pinned(chat, view_handoff=1)) as window:
                    key = open_window(window, chat)
                    moved(ws, window, chat, key)
                    moved(window, ws, chat, key, "return", "back")
            if cause == "switch":
                new_chat(ws, "other")
                ws.send(json.dumps({"type":"chat:session:switch","id":chat,"request_id":"return"}))
                frame(ws, "chat:session")
            if cause == "proof":
                row["review_id"] = "f" * 48
            if cause == "change":
                grok.cli.write_text(grok.cli.read_text() + "\n")
            if cause == "stale":
                review(ws, chat, "new-proof")
            if cause == "tamper":
                row["profile_id"] = "0" * 32
            denied(confirm(ws, chat, row))
    assert not calls(grok) and not grok.source.exists()


@pytest.mark.parametrize("mode", ["conflict", "escape", "failure"])
def test_registry_conflicts_and_partial_setup_are_never_retried(grok, mode):
    (grok.home / "mode").write_text(mode)
    with opened(grok) as (_, ws, chat):
        row = review(ws, chat)
        reply = confirm(ws, chat, row)
        assert not reply["ok"] and "synthetic private" not in json.dumps(reply)
        if mode != "conflict":
            assert reply["error"]["commit_state"] == "unknown"
        elif mode == "conflict":
            assert not grok.source.exists()
        attempts = calls(grok)
        denied(confirm(ws, chat, row))
        assert calls(grok) == attempts
        assert not any(args[1] == "enable" for args in attempts)
    assert not (grok.base / ".mcp.json").exists()


def test_interrupted_enable_requires_new_approval_on_the_installed_profile(grok):
    with opened(grok) as (_, ws, chat):
        assert confirm(ws, chat, review(ws, chat))["ok"]
    with opened(grok, "next") as (_, ws, chat):
        (grok.home / "mode").write_text("enable-failed")
        row = review(ws, chat)
        assert row["action"] == "switch"
        reply = confirm(ws, chat, row)
        assert not reply["ok"] and reply["error"]["commit_state"] == "unknown"
        previous = calls(grok)
        denied(confirm(ws, chat, row))
        (grok.home / "mode").unlink()
        retry = review(ws, chat, "new-review")
        assert retry["action"] == "repair"
        assert calls(grok) == previous
        assert confirm(ws, chat, retry, rid="finish")["ok"]
        assert [cmd[1] for cmd in calls(grok)[len(previous):]] == ["list", "enable"]


@pytest.mark.parametrize("cause", ["target", "source", "receipt", "lock"])
def test_a_review_does_not_overwrite_changed_installations(grok, cause):
    with opened(grok) as (_, ws, chat):
        assert confirm(ws, chat, review(ws, chat))["ok"]
        before = calls(grok)
        row = review(ws, chat, "check")
        victim = {"source": grok.source / ".mcp.json", "target": grok.target / ".mcp.json",
                  "receipt": grok.source / ".variant1-installation.json",
                  "lock": grok.source.parent / ".variant1-peer-install.lock"}[cause]
        if cause == "lock":
            victim.unlink()
            victim.symlink_to(grok.cli)
        else:
            victim.write_text("changed during review")
        data = victim.read_bytes()
        denied(confirm(ws, chat, row, rid="change"))
        assert victim.read_bytes() == data and calls(grok) == before


@pytest.mark.parametrize("case", ["not-selected", "trial", "unmanaged", "link", "exec-link"])
def test_setup_requires_an_enabled_source_host_and_owned_paths(grok, case):
    if case == "not-selected":
        del grok.options["VARIANT1_RUST_GROK_EXECUTABLE"]
    if case == "unmanaged":
        grok.source.mkdir(parents=True)
        (grok.source / "customer").write_text("keep me")
    if case == "link":
        grok.source.parent.symlink_to(grok.base)
    if case == "exec-link":
        ref = grok.base / "other-tool"
        ref.symlink_to(grok.cli)
        grok.options["VARIANT1_RUST_GROK_EXECUTABLE"] = str(ref)
    with opened(grok, mode="native-trial" if case == "trial" else "native") as (_, ws, chat):
        if case in {"not-selected", "trial"}:
            assert status(ws, chat).get("guarded_setup") is not True
        denied(invoke(ws, chat, "deny", review=True))
    assert not calls(grok)
    if case == "unmanaged":
        assert (grok.source / "customer").read_text() == "keep me"

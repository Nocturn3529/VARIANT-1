"""Trial admission must agree with the standard stores in the stopped copy."""

import json
import os
import subprocess

import pytest

from tests import test_rust_host as api
from tests.test_rust_host_profile_check import snapshot


pytestmark = pytest.mark.skipif(not api.BINARY, reason="requires a native Rust host")

PATHS = {
    "VARIANT1_CONVERSATION_DB": "data/conversations/conversations.sqlite3",
    "VARIANT1_WORK_DB": "data/work/work.sqlite3",
    "VARIANT1_AGENT_SNAPSHOT_DIR": "data/agent",
    "VARIANT1_AGENT_SNAPSHOT_DB": "data/agent/snapshots.sqlite3",
    "VARIANT1_EXECUTION_DB": "data/execution/execution.sqlite3",
    "VARIANT1_CODING_DB": "data/coding/coding.sqlite3",
    "VARIANT1_CODING_WORKTREE_ROOT": "data/coding/worktrees",
    "VARIANT1_BROWSER_FABRIC_DB": "data/browser/browser-fabric.sqlite3",
    "VARIANT1_BROWSER_PROFILE_ROOT": "data/browser/profiles",
    "VARIANT1_CONFIG": "config",
    "VARIANT1_AUTOMATIONS": "config/automations.json",
}


@pytest.mark.parametrize("packaged", [False, True])
@pytest.mark.parametrize("key", PATHS)
def test_trial_refuses_storage_redirects_before_ownership(tmp_path, key, packaged):
    profile = tmp_path / "trial Ω"
    home = tmp_path / "home"
    app = tmp_path / "empty installation" if packaged else api.ROOT
    if packaged:
        app.mkdir()
    profile.mkdir()
    home.mkdir()
    env = api.environment(profile, os.getpid())
    for name in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"):
        env[name] = str(home)
    env["VARIANT1_RUST_HOST_MODE"] = "native" if packaged else "native-trial"
    parent = profile if key in {"VARIANT1_CONVERSATION_DB", "VARIANT1_WORK_DB", "VARIANT1_CONFIG"} else tmp_path
    env[key] = str(parent / "private-sentinel" / PATHS[key])
    args = [api.BINARY, "--app-root", app, "--port-file", profile / "backend.json", "--port", "0"]
    if packaged:
        env["VARIANT1_RUST_PACKAGED"] = "1"
        args.extend(["--trial-profile", profile])
    before = snapshot(tmp_path)
    result = subprocess.run(args, cwd=profile, env=env, capture_output=True, timeout=12)
    assert result.returncode != 0 and b"trial storage must use standard profile paths" in result.stderr
    assert b"private-sentinel" not in result.stderr + result.stdout
    assert snapshot(tmp_path) == before


@pytest.mark.parametrize("selection", ["exact", "empty", "regular-custom"])
def test_trial_defaults_and_explicit_regular_source_locations(tmp_path, monkeypatch, selection):
    regular = selection == "regular-custom"
    for folder in ("config", "custom"):
        directory = tmp_path / folder
        directory.mkdir()
        task = {"id": folder, "name": folder, "prompt": "unused", "enabled": False}
        (directory / "automations.json").write_text(json.dumps({"tasks": [task]}))

    original = api.environment

    def environment(profile, owner):
        env = original(profile, owner)
        if regular:
            env["VARIANT1_CONFIG"] = str(profile / "custom")
            env["VARIANT1_WORK_DB"] = str(profile / "custom/work.sqlite3")
            env["VARIANT1_CONVERSATION_DB"] = str(profile / "custom/chat.sqlite3")
        else:
            env.update({key: str(profile / path) if selection == "exact" else "" for key, path in PATHS.items()})
        return env

    monkeypatch.setattr(api, "environment", environment)
    with api.running(tmp_path, mode="native" if regular else "native-trial") as host:
        with host.ws() as ws:
            assert api.native_session(ws)
            ws.send('{"type":"automation:list","request_id":"review"}')
            schedule, = api.frame(ws, "automations", request_id="review")["items"]
            assert schedule["id"] == ("custom" if regular else "config")
            assert schedule["enabled"] is False
        host.shutdown()
    for key, custom in (("VARIANT1_WORK_DB", "work"), ("VARIANT1_CONVERSATION_DB", "chat")):
        assert (tmp_path / "custom" / (custom + ".sqlite3")).is_file() == regular
        assert (tmp_path / PATHS[key]).is_file() != regular

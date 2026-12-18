"""A saved project should not silently move to a different directory."""

import json
from pathlib import Path
import sys

import pytest

from tests import test_rust_host as api
from tests.test_rust_host import provider
from tests.test_rust_host_project_environment import bind
from tests.test_rust_host_release_handoff import current


pytestmark = pytest.mark.skipif(not api.BINARY, reason="requires the native Rust host")


def replace_folder(path, replacement):
    path.rename(path.with_name("original"))
    try:
        path.symlink_to(replacement, target_is_directory=True)
    except OSError as exc:
        if getattr(exc, "winerror", None) != 1314:
            raise
        pytest.skip("the Windows account cannot create directory links")


def view(ws, sid):
    ws.send('{"type":"chat:sessions"}')
    summary = next(s for s in api.frame(ws, "chat:sessions")["items"] if s["id"] == sid)
    ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
    full = api.frame(ws, "chat:session")["session"]
    return [(s["project"], s["project_revision"]) for s in (summary, full)]


@pytest.mark.parametrize("parent", [False, True])
def test_redirected_project_keeps_its_saved_root_until_reselected(tmp_path, parent):
    project = tmp_path / "folder" / "sample"
    alternate = tmp_path / "alternate" / "sample"
    project.mkdir(parents=True)
    alternate.mkdir(parents=True)
    profile = tmp_path / "profile"
    profile.mkdir()
    with api.running(profile, mode="native") as host, host.ws() as ws:
        sid = api.native_session(ws)
        result = bind(ws, sid, "choose", str(project))
        expected = [(result["project"], result["project_revision"])] * 2
        assert view(ws, sid) == expected
        host.shutdown()
    if parent:
        replace_folder(project.parent, alternate.parent)
    else:
        replace_folder(project, alternate)
    with api.running(profile, mode="native") as host, host.ws() as ws:
        assert api.native_session(ws) == sid
        assert view(ws, sid) == expected
        rebound = bind(ws, sid, "choose-again", str(alternate))
        assert rebound["project_revision"] == result["project_revision"] + 1
        assert Path(rebound["project"]["root"]).samefile(alternate)
        assert view(ws, sid) == [(rebound["project"], rebound["project_revision"])] * 2
        host.shutdown()


@pytest.mark.parametrize("op", ["process:start", "terminal:open"])
def test_redirected_project_cannot_supply_an_implicit_working_directory(tmp_path, op):
    project = tmp_path / "chosen"
    alternate = tmp_path / "other"
    project.mkdir()
    alternate.mkdir()
    with api.running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = api.native_session(ws)
        result = bind(ws, sid, "set", str(project))
        replace_folder(project, alternate)
        command = [sys.executable, "-I", "-B", "-c", "pass"]
        args = {"command": command} if op == "process:start" else {
            "argv": command, "force_pipe_fallback": True,
        }
        blocked = api.execution(ws, sid, op, cwd=".", outcome="rejected", **args)
        assert blocked["reason_code"] == "execution_project_unavailable"
        rebound = bind(ws, sid, "new", str(alternate))
        assert rebound["project_revision"] == result["project_revision"] + 1
        row = api.execution(ws, sid, op, cwd=".", **args)
        cwd = row["recipe"]["cwd"] if op == "process:start" else row["cwd"]
        assert Path(cwd).samefile(alternate)
        host.shutdown()


@pytest.mark.parametrize("redirect", [False, True])
def test_unavailable_project_retains_the_turn_until_explicit_resubmission(tmp_path, provider, redirect):
    project = tmp_path / "saved"
    alternate = tmp_path / "replacement"
    project.mkdir()
    alternate.mkdir()
    with api.running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = api.native_session(ws)
        assert bind(ws, sid, "choose", str(project))["ok"]
        before = current(ws)
        if redirect:
            replace_folder(project, alternate)
        else:
            project.rmdir()
        text = "Use the project I selected"
        api.submit(ws, sid, "first", text)
        denied = api.frame(ws, "chat:rejected", session_id=sid, ticket_id="first")
        assert denied["error"] == "project_root_unavailable"
        assert "Manage chat" in denied["text"] and str(tmp_path) not in denied["text"]
        assert current(ws)["messages"] == before["messages"]
        assert not provider.calls
        assert bind(ws, sid, "select", str(alternate))["ok"]
        assert current(ws)["messages"] == before["messages"]
        assert not provider.calls
        api.submit(ws, sid, "second", text)
        assert api.finish(ws, sid, "second") == "Answer from test-A"
        assert len(provider.calls) == 1
        host.shutdown()

"""An installed trial needs an explicit matching desktop selection on every launch."""

import json
import os
from pathlib import Path
import subprocess

import psutil
import pytest

from tests.host import test_host as hosts
from tests.host.test_host import BINARY, finish, frame, inventory, provider, running, submit, worker_reply
from tests.packaging.test_packaged import WORKER, bundle, copy_package
from tests.profiles.test_profile_check import snapshot
from tests.profiles.test_profile_trial import _jobs
from tests.profiles.test_profile_work import _leased


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


def test_package_trial_refuses_conflicts_before_worker_validation(bundle, tmp_path):
    app, exe, _ = bundle
    other = tmp_path / "unrelated profile"
    other.mkdir()
    (tmp_path / "config").mkdir()
    (tmp_path / "config/llm_config.json").write_text("{}")
    record = tmp_path / "backend.json"
    env = hosts.environment(tmp_path, os.getpid())
    for key in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"):
        env[key] = str(tmp_path.parent)
    env["VARIANT1_RUST_HOST_MODE"] = "native"
    selection = ["--trial-profile", tmp_path]
    before = snapshot(tmp_path)
    for args, port, overrides, error in [
        (["--trial-profile", other], record, {}, "selected existing profile"),
        (["--trial-profile", "."], record, {}, "selected existing profile"),
        (selection, other / "backend.json", {}, "selected existing profile"),
        (selection * 2, record, {}, "repeated host option"),
        (selection, record, {"VARIANT1_RUST_PACKAGED": "0"}, "selected existing profile"),
        (selection, record, {"VARIANT1_UI_PID": ""}, "requires a desktop owner"),
        (selection, record, {"VARIANT1_RUST_HOST_MODE": "adapter"}, "requires explicit native"),
        ([], record, {"VARIANT1_RUST_HOST_MODE": "native-trial"}, "requires explicit native"),
        (selection, record, {}, "missing installed component"),
    ]:
        result = subprocess.run(
            [exe, "--app-root", app, "--port-file", port, *args],
            cwd=tmp_path, env={**env, **overrides}, text=True, capture_output=True, timeout=15,
        )
        assert result.returncode and error in result.stderr, result
        assert snapshot(tmp_path) == before


@pytest.mark.skipif(not WORKER, reason="requires a frozen CPython worker")
def test_installed_trial_retains_lease_and_worker_identity_on_relaunch(tmp_path, provider, bundle):
    app, _, worker = bundle
    copy_package(worker)
    assert not (app / "worker").exists()
    assert not (app / "backend").exists()
    _leased(tmp_path)
    initial = _jobs(tmp_path)
    for launch in range(2):
        with running(tmp_path, mode="native", packaged_trial=True) as host:
            health = host.call("GET", "/health").json()
            assert health["work"] == {"ready": False, "scheduler_running": False, "trial_profile": True}
            assert health["coding"]["status"] == "paused"
            for child in psutil.Process(host.proc.pid).children():
                try:
                    assert Path(child.exe()).samefile(worker) and child.cmdline()[1:] == ["--speech-worker"]
                    child.wait(timeout=12)
                except (psutil.NoSuchProcess, psutil.ZombieProcess):
                    pass
            assert not psutil.Process(host.proc.pid).children()
            with host.ws() as ws:
                frame(ws, "hello", service_runtime="native", trial_profile=True)
                ws.send('{"type":"chat:sessions"}')
                chat = frame(ws, "chat:sessions")["active_id"]
                ws.send(json.dumps({"type": "chat:session:get", "id": chat}))
                session = frame(ws, "chat:session")["session"]
                ws.send('{"type":"automation:run","request_id":"run","id":"fixture"}')
                frame(ws, "automation:error", request_id="run", error="trial_profile")
                if launch == 0:
                    original = chat
                    assert not provider.calls
                    provider.tool = {"code": "import sys; assert sys.frozen; print('trial')"}
                    submit(ws, chat, "explicit", "one request")
                    finish(ws, chat, "explicit")
                    result = worker_reply(provider)
                    assert result["status"] == "ok" and result["text"].strip() == "trial"
                    current, = inventory(ws)
                    assert Path(psutil.Process(current["pid"]).exe()).samefile(worker)
                else:
                    assert chat == original and session["messages"][-1]["text"] == "Answer from test-A"
            host.shutdown()
        assert _jobs(tmp_path) == initial
        assert len(provider.calls) == 2

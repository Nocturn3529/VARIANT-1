"""Isolated installed-layout tests. No user profile or system installation."""

import json
import os
from pathlib import Path
import shutil
import subprocess

import psutil
import pytest

from tests import test_rust_host as development
from tests.test_rust_host import BINARY, ROOT, finish, inventory, native_session, provider, running, submit, worker_reply


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
WORKER = os.environ.get("VARIANT1_RUST_TEST_WORKER")
SUFFIX = ".exe" if os.name == "nt" else ""


@pytest.fixture
def bundle(tmp_path_factory, monkeypatch):
    root = tmp_path_factory.mktemp("relocated") / "Test 東京" / "Contents" / "Resources"
    host = root / "bin" / ("variant1-host" + SUFFIX)
    host.parent.mkdir(parents=True)
    (root / "config").mkdir()
    version = json.loads((ROOT / "package.json").read_bytes())["version"]
    (root / "package.json").write_text(json.dumps({"version": version}))
    shutil.copy2(BINARY, host)
    monkeypatch.setattr(development, "ROOT", root)
    monkeypatch.setattr(development, "BINARY", str(host))
    source = development.environment

    def installed(profile, owner):
        env = source(profile, owner)
        env["VARIANT1_RUST_PACKAGED"] = "1"
        return env

    monkeypatch.setattr(development, "environment", installed)
    return root, host, root / "bin" / ("variant1-worker" + SUFFIX)


def test_unsafe_install_fails_before_dispatch(tmp_path, bundle):
    app, host, worker = bundle
    config = tmp_path / "config"
    config.mkdir()
    settings = config / "llm_config.json"
    settings.write_text("{}")
    env = development.environment(tmp_path, os.getpid())
    env["VARIANT1_RUST_HOST_MODE"] = "native"
    record = tmp_path / "backend.json"

    def refused(reason, *, exe=host, port=record, **changes):
        result = subprocess.run(
            [str(exe), "--app-root", str(app), "--port-file", str(port)],
            cwd=tmp_path, env={**env, **changes}, capture_output=True, timeout=12,
        )
        assert result.returncode and reason in result.stderr, result
        assert not port.exists() and not (tmp_path / "data").exists()

    refused(b"requires explicit native", VARIANT1_RUST_HOST_MODE="adapter")
    refused(b"invalid packaged host selector", VARIANT1_RUST_PACKAGED="maybe")
    refused(b"requires a desktop owner", VARIANT1_UI_PID="")
    refused(b"must be separate", VARIANT1_DATA_DIR=str(app))
    refused(b"must belong to the profile", port=tmp_path / "other.json")
    refused(b"missing installed component")
    (app / "bin/_internal").mkdir()
    refused(b"missing installed component")
    if os.name != "nt":
        worker.symlink_to(host)
        refused(b"invalid installed component")
        worker.unlink()
    worker.write_bytes(b"never launched")
    worker.chmod(0o700)
    refused(b"unexpected installed host", exe=BINARY)
    settings.write_text(json.dumps({"action_surface": {"kernel": {"worker_executable": BINARY}}}))
    refused(b"requires the installed worker")
    (app / "package.json").write_text('{"version":"0.not-current"}')
    refused(b"versions differ")


@pytest.mark.skipif(not WORKER, reason="requires the frozen CPython worker and _internal")
def test_installed_host_restores_real_worker_without_checkout(tmp_path, provider, bundle):
    app, _, worker = bundle
    source = Path(WORKER)
    assert source.is_absolute()
    shutil.copy2(source, worker)
    shutil.copytree(source.parent / "_internal", worker.parent / "_internal", symlinks=True)
    assert not (app / "backend").exists()
    state = []
    for attempt in range(2):
        with running(tmp_path, mode="native") as host:
            with host.ws() as ws:
                sid = native_session(ws)
                provider.tool = {"code": "import sys; assert sys.frozen; print('範囲')"}
                submit(ws, sid, "packaged-" + str(attempt), "run once")
                finish(ws, sid, "packaged-" + str(attempt))
                result = worker_reply(provider)
                assert result["status"] == "ok" and result["text"].strip() == "範囲", result
                current, = inventory(ws)
                child = psutil.Process(current["pid"])
                assert Path(child.exe()).samefile(worker)
                assert child.ppid() == host.proc.pid
                state.append((sid, current["generation"]))
            host.shutdown()
            assert not child.is_running() and not host.record.exists()
    assert state[0][0] == state[1][0]
    assert state[1][1] > state[0][1] > 0

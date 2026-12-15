"""Native source launch uses the agent worker independently of the web server."""

import json
import os
import shutil
import subprocess
from pathlib import Path

import psutil
import pytest

from tests import test_rust_host as hosts

pytestmark = pytest.mark.skipif(not hosts.BINARY, reason="requires the Rust host executable")


def source(tmp_path):
    root = tmp_path / "worker only 東京"
    original = hosts.ROOT / "backend"
    for raw in (original / "worker_sources.txt").read_text(encoding="utf-8").splitlines():
        name = raw.strip()
        if not name or name.startswith("#"):
            continue
        assert not Path(name).is_absolute() and ".." not in Path(name).parts
        target = root / "backend" / name
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(original / name, target)
    venv = root / "backend/.venv"
    if os.name == "nt":
        (venv / "Scripts").mkdir(parents=True)
        shutil.copyfile(original / ".venv/Scripts/python.exe", venv / "Scripts/python.exe")
        shutil.copyfile(original / ".venv/pyvenv.cfg", venv / "pyvenv.cfg")
    else:
        venv.symlink_to(original / ".venv", target_is_directory=True)
    (root / "config").mkdir()
    shutil.copyfile(hosts.ROOT / "config/llm_config.default.json", root / "config/llm_config.default.json")
    assert not (root / "backend/server.py").exists()
    return root


@pytest.mark.parametrize("mode", ["native", "native-trial"])
def test_source_host_opens_without_python_server(tmp_path, monkeypatch, mode):
    root = source(tmp_path)
    monkeypatch.setattr(hosts, "ROOT", root)
    profile = tmp_path / "profile"
    profile.mkdir()
    with hosts.loopback_provider(profile) as provider, hosts.running(profile, mode=mode) as host, host.ws() as ws:
        sid = hosts.native_session(ws)
        assert sid and not psutil.Process(host.proc.pid).children()
        if os.name != "nt" and mode == "native":
            provider.tool = {"code": "print(6 * 7)"}
            hosts.submit(ws, sid, "cell", "Calculate the product.")
            hosts.finish(ws, sid, "cell")
            assert json.loads(provider.calls[-1]["messages"][-1]["content"])["text"].strip() == "42"
        host.shutdown()
    assert not (root / "backend/server.py").exists()


@pytest.mark.parametrize("mode,missing", [
    ("adapter", "server.py"),
    ("native", "kernel_runtime/worker_main.py"),
    ("native-trial", "kernel_runtime/mutation_worker.py"),
])
def test_missing_mode_entrypoint_fails_before_opening_a_profile(tmp_path, mode, missing):
    root = source(tmp_path)
    if mode != "adapter":
        (root / "backend" / missing).unlink()
        (root / "backend/server.py").write_text("raise AssertionError", encoding="utf-8")
    profile = tmp_path / "profile"
    profile.mkdir()
    env = hosts.environment(profile, os.getpid())
    env["VARIANT1_RUST_HOST_MODE"] = mode
    if mode == "native-trial":
        home = tmp_path / "home"
        home.mkdir()
        env.update(HOME=str(home), USERPROFILE=str(home), APPDATA=str(home / "Roaming"),
                   LOCALAPPDATA=str(home / "Local"), XDG_CONFIG_HOME=str(home / "preferences"))
    before = {p.relative_to(profile) for p in profile.rglob("*")}
    result = subprocess.run(
        [hosts.BINARY, "--app-root", root, "--port-file", profile / "backend.json"],
        env=env, cwd=profile, capture_output=True, text=True, timeout=10,
    )
    assert result.returncode and "provide the checkout" in result.stderr
    assert {p.relative_to(profile) for p in profile.rglob("*")} == before

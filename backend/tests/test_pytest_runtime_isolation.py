"""The default pytest process must never construct services on real VARIANT-1 data."""

from __future__ import annotations

import asyncio
import json
import os
from pathlib import Path
import subprocess
import sys

import pytest


def _contains(parent: Path, child: Path) -> bool:
    try:
        child.relative_to(parent)
        return True
    except ValueError:
        return False


def test_pytest_runtime_roots_are_isolated_before_server_import():
    project = Path(__file__).resolve().parents[2]
    backend = project / "backend"
    runtime_root = Path(os.environ["VARIANT1_TEST_RUNTIME_ROOT"]).resolve()
    data_dir = Path(os.environ["VARIANT1_DATA_DIR"]).resolve()
    config_dir = Path(os.environ["VARIANT1_CONFIG"]).resolve()

    assert _contains(runtime_root, data_dir)
    assert _contains(data_dir, config_dir)
    for protected in (
        (project / "data").resolve(),
        (backend / "data").resolve(),
        (project / "config").resolve(),
    ):
        assert not _contains(protected, data_dir)
        assert not _contains(protected, config_dir)

    settings = Path(os.environ["VARIANT1_LLM_CONFIG"]).resolve()
    shipped = project / "config" / "llm_config.default.json"
    assert settings.parent == config_dir and not settings.samefile(shipped)
    assert settings.read_bytes() == shipped.read_bytes()


def test_server_router_persists_settings_only_in_its_profile(server):
    shipped = Path(server.APP_ROOT) / "config" / "llm_config.default.json"
    shipped_before = shipped.read_bytes()
    router = server.APP.router
    settings = Path(router.config_path).resolve()
    assert settings.parent == Path(server.CONFIG_DIR).resolve()
    assert settings == Path(os.environ["VARIANT1_LLM_CONFIG"]).resolve()
    assert not settings.samefile(shipped)
    new_mode = "cloud" if router.mode == "local" else "local"
    router.commit_default_model_route(new_mode)
    assert json.loads(settings.read_bytes())["mode"] == new_mode
    assert shipped.read_bytes() == shipped_before


@pytest.mark.parametrize("linked_dir", ["data", "config"])
def test_supplied_root_cannot_seed_settings_through_an_external_directory_link(tmp_path, linked_dir):
    root = tmp_path / "runner"
    outside = tmp_path / "outside"
    data = root / "variant1-data"
    link = data if linked_dir == "data" else data / "config"
    settings = outside / "config" / "llm_config.json" if linked_dir == "data" else outside / "llm_config.json"
    link.parent.mkdir(parents=True)
    settings.parent.mkdir(parents=True)
    settings.write_bytes(b"keep original settings")
    try:
        link.symlink_to(outside, target_is_directory=True)
    except OSError as exc:
        if os.name != "nt":
            raise
        if exc.winerror != 1314:
            raise
        import _winapi
        _winapi.CreateJunction(str(outside), str(link))

    result = subprocess.run(
        [sys.executable, "-I", "-B", str(Path(__file__).with_name("conftest.py"))],
        env={**os.environ, "VARIANT1_TEST_RUNTIME_ROOT": str(root)},
        capture_output=True, text=True, timeout=10,
    )
    assert result.returncode != 0
    assert "outside its test runtime root" in result.stderr
    assert settings.read_bytes() == b"keep original settings"


async def test_server_peers_and_goal_idle_share_the_admitted_chat(server, monkeypatch):
    runtime = server.APP.require_runtime()
    chat_id = runtime.sessions.create_session()
    peer_id = f"chat:{chat_id}"
    assert runtime.peers.get_peer(peer_id)["status"] == "idle"
    notified = asyncio.Event()

    async def observe_idle(owner):
        if owner == chat_id:
            notified.set()

    monkeypatch.setattr(runtime.goals, "continue_if_idle", observe_idle)
    admission = runtime.session_runtimes.try_reserve_run(chat_id)
    assert admission
    try:
        assert runtime.peers.get_peer(peer_id)["status"] == "busy"
    finally:
        runtime.session_runtimes.finish_run(admission, status="completed")
    await asyncio.wait_for(notified.wait(), timeout=5)
    assert runtime.peers.get_peer(peer_id)["status"] == "idle"

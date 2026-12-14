"""A native writer and its SQLite sidecars must belong to the selected profile."""

import json
import os
from pathlib import Path
import subprocess
import time

import pytest

from tests import test_rust_host as api


pytestmark = pytest.mark.skipif(not api.BINARY, reason="requires the Rust host executable")


def rejected(profile, **overrides):
    env = api.environment(profile, os.getpid())
    env.update(VARIANT1_RUST_HOST_MODE="native", **overrides)
    record = profile / "backend.json"
    args = [api.BINARY, "--app-root", api.ROOT, "--port-file", record, "--port", "0"]
    with subprocess.Popen(args, cwd=profile, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        try:
            deadline = time.monotonic() + 12
            while proc.poll() is None and not record.exists() and time.monotonic() < deadline:
                time.sleep(0.02)
            assert not record.exists(), "unexpected native listener"
            stdout, stderr = proc.communicate(timeout=2)
            assert proc.returncode == 78 and b"native database" in stderr
            assert b"private-sentinel" not in stdout + stderr
        finally:
            if proc.poll() is None:
                proc.terminate()
                proc.wait(timeout=8)
    assert not (profile / "config/tools.json").exists()


@pytest.mark.parametrize("key", ["VARIANT1_CONVERSATION_DB", "VARIANT1_WORK_DB",
                                 "VARIANT1_AGENT_SNAPSHOT_DB", "VARIANT1_AGENT_SNAPSHOT_DIR"])
def test_external_override_cannot_write_another_profile(tmp_path, key):
    profile = tmp_path / "trial"
    profile.mkdir()
    other = tmp_path / "other"
    other.mkdir()
    target = other / "private-sentinel.sqlite3"
    rejected(profile, **{key: str(target)})
    assert not target.exists()
    assert not list(other.iterdir())


@pytest.mark.parametrize("key", ["VARIANT1_CONVERSATION_DB", "VARIANT1_WORK_DB",
                                 "VARIANT1_AGENT_SNAPSHOT_DB", "VARIANT1_AGENT_SNAPSHOT_DIR"])
def test_offline_report_warns_without_opening_the_selected_custom_database(tmp_path, key):
    profile = tmp_path / "trial"
    profile.mkdir()
    env = api.environment(profile, os.getpid())
    other = tmp_path / "private-sentinel"
    other.write_bytes(b"not a database")
    env[key] = str(other)
    run = subprocess.run([api.BINARY, "--check-profile", profile, "--verify-upgrade"],
                         env=env, cwd=profile, capture_output=True, check=True, timeout=12)
    assert not run.stderr and b"private-sentinel" not in run.stdout
    report = json.loads(run.stdout)
    assert report["status"] == "review" and report["verified_upgrades"] == []
    assert report["warnings"].count("custom_database_locations") == 1
    assert other.read_bytes() == b"not a database" and not (profile / "data").exists()


@pytest.mark.parametrize("target", ["shared.sqlite3", "shared.sqlite3-wal", ".native-work.lock",
                                    "new/../shared.sqlite3", "relative"])
def test_override_cannot_share_a_writer_or_its_recovery_files(tmp_path, target):
    root = tmp_path / "stores"
    selected = root / target if target != "relative" else target
    rejected(tmp_path, VARIANT1_CONVERSATION_DB=str(selected),
             VARIANT1_WORK_DB=str(root / "shared.sqlite3"))
    assert not root.exists()


@pytest.mark.parametrize("target", ["conversations/conversations.sqlite3", "work/work.sqlite3-journal",
                                    "work/.native-work.lock", "astb/astb.sqlite3"])
def test_agent_snapshot_must_not_overlap_other_stores(tmp_path, target):
    rejected(tmp_path, VARIANT1_AGENT_SNAPSHOT_DB=str(tmp_path / "data" / target))


@pytest.mark.parametrize("area", ["work", "conversations", "agent"])
def test_orphaned_sidecar_cannot_be_attached_to_a_new_database(tmp_path, area):
    parent = tmp_path / "data" / area
    parent.mkdir(parents=True)
    name = ("snapshots" if area == "agent" else area) + ".sqlite3"
    sidecar = parent / (name + "-wal")
    sidecar.write_bytes(b"private-sentinel")
    rejected(tmp_path)
    assert sidecar.read_bytes() == b"private-sentinel"
    assert not (parent / name).exists()


@pytest.mark.skipif(os.name == "nt", reason="POSIX link fixtures")
@pytest.mark.parametrize("area", ["conversations", "work", "agent"])
@pytest.mark.parametrize("entry", ["directory", "database", "hardlink", "-journal", "-shm", "-wal"])
def test_redirected_store_or_sidecar_is_rejected_before_setup(tmp_path, area, entry):
    profile, other = tmp_path / "trial", tmp_path / "private-sentinel"
    parent = profile / "data" / area
    parent.parent.mkdir(parents=True)
    other.mkdir()
    target = other / "original"
    target.touch()
    if entry == "directory":
        parent.symlink_to(other, target_is_directory=True)
    else:
        parent.mkdir()
        path = parent / (("snapshots" if area == "agent" else area) + ".sqlite3")
        if entry == "hardlink":
            os.link(target, path)
        elif entry == "database":
            path.symlink_to(target)
        else:
            path.touch()
            Path(str(path) + entry).symlink_to(target)
    rejected(profile)
    assert list(other.iterdir()) == [target] and target.read_bytes() == b""


def test_profile_local_database_choices_survive_restart(tmp_path, monkeypatch):
    original = api.environment
    root = tmp_path / "private stores Ω"

    def environment(profile, owner):
        return {**original(profile, owner), "VARIANT1_CONVERSATION_DB": str(root / "chat.sqlite3"),
                "VARIANT1_WORK_DB": str(root / "work.sqlite3")}

    monkeypatch.setattr(api, "environment", environment)
    chats = []
    for _ in range(2):
        with api.running(tmp_path, mode="native") as host:
            with host.ws() as ws:
                chats.append(api.native_session(ws))
            host.shutdown()
    assert chats[0] and chats[0] == chats[1]
    for name in ("chat.sqlite3", "work.sqlite3"):
        assert (root / name).stat().st_size > 0

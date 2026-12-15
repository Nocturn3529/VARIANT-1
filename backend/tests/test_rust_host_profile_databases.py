"""A native writer and its SQLite sidecars must belong to the selected profile."""

from contextlib import closing
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import time

import pytest

from tests import test_rust_host as api
from tests.test_rust_host_profile_check import check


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
                                 "VARIANT1_AGENT_SNAPSHOT_DB", "VARIANT1_AGENT_SNAPSHOT_DIR",
                                 "VARIANT1_CODING_DB", "VARIANT1_CODING_WORKTREE_ROOT", "VARIANT1_EXECUTION_DB",
                                 "VARIANT1_BROWSER_FABRIC_DB", "VARIANT1_BROWSER_PROFILE_ROOT"])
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


@pytest.mark.parametrize("target", [
    "model-usage.sqlite3", "session-context.sqlite3-wal", "astb/kernel-mounts.sqlite3",
    "astb/kernel-tool-receipts.sqlite3", "astb/artifacts/artifact-grants.sqlite3",
    "astb/catalog-releases/artifact-grants.sqlite3", "extensions/extensions.sqlite3",
    "extensions/mcp-requests.sqlite3", "execution/execution.sqlite3",
    "execution/execution.sqlite3.owner.lock", "coding/coding.sqlite3-journal",
    "coding/worktrees/.variant1.owner.lock", "browser/browser-fabric.sqlite3",
    "browser/operations/journal.sqlite3", "browser/operations/profile.key",
    "browser/operations.identity", "astb/kernel-cells.sqlite3.owner.lock",
    "astb/kernels.owner.lock", ".host-writer.lock", ".host-lifecycle.lock",
    "astb/kernel-tool-receipts.sqlite3.owner.lock",
])
def test_chat_location_cannot_alias_a_native_service(tmp_path, target):
    rejected(tmp_path, VARIANT1_CONVERSATION_DB=str(tmp_path / "data" / target))


@pytest.mark.parametrize("alternate", ["VARIANT1_EXECUTION_DB", "VARIANT1_CODING_DB",
                                      "VARIANT1_BROWSER_FABRIC_DB"])
def test_service_overrides_reserve_files_and_sidecars_before_any_setup(tmp_path, alternate):
    shared = tmp_path / "private-sentinel" / "jobs.sqlite3"
    rejected(tmp_path, **{alternate: str(shared), "VARIANT1_WORK_DB": str(shared) + "-shm"})
    assert not shared.parent.exists()


@pytest.mark.parametrize("target", ["backend.json", "data/agent/snapshots.sqlite3/substore", "data/work",
                                    "desktop.lock", "desktop.window.lock", "desktop.client.lock",
                                    "desktop.ack.lock", "desktop.trial.ready.lock", "desktop.native.focus.lock",
                                    "desktop.python.focus.lock", "desktop.adapter.ready.lock",
                                    "config/llm_config.json.lock", "config/tools.json.lock",
                                    "config/messaging.sqlite3", "config/messaging.sqlite3-wal",
                                    "config/.native-messaging.lock",
                                    "private/secretstore.key", "private/credential-access", "config/tools.json"])
def test_writer_cannot_occupy_a_directory_or_the_connection_record(tmp_path, target):
    rejected(tmp_path, VARIANT1_CONVERSATION_DB=str(tmp_path / target))


@pytest.mark.skipif(sys.platform != "darwin", reason="Mac filenames share canonical Unicode spellings")
def test_mac_composed_and_decomposed_names_cannot_hide_a_shared_database(tmp_path):
    rejected(tmp_path, VARIANT1_CONVERSATION_DB=str(tmp_path / "data/Café.sqlite3"),
             VARIANT1_WORK_DB=str(tmp_path / "data/CAFE\u0301.sqlite3"))


@pytest.mark.skipif(os.name == "nt", reason="symbolic links need additional Windows privileges")
@pytest.mark.parametrize("link", ["symlink", "hardlink"])
def test_native_tool_receipts_never_write_through_a_link(tmp_path, link):
    other = tmp_path / "private-sentinel"
    other.touch()
    profile = tmp_path / "trial"
    ledger = profile / "data/astb/kernel-tool-receipts.sqlite3"
    ledger.parent.mkdir(parents=True)
    if link == "symlink":
        ledger.symlink_to(other)
    else:
        ledger.hardlink_to(other)
    try:
        rejected(profile)
    finally:
        assert other.read_bytes() == b""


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


def checkpoint(profile):
    from agent_engine.sqlite_snapshot_store import SQLiteRunSnapshotStore
    from tests.test_snapshot_utils import _commit_snapshot

    path = profile / "data" / "agent" / "snapshots.sqlite3"
    store = SQLiteRunSnapshotStore(str(path))
    for step in (1, 2):
        _commit_snapshot(store, "private-sentinel", {
            "run_id": "run-1", "source": "chat", "chat_id": "chat-1", "status": "in_progress",
            "updated_at": time.time(), "main": {"loop": {"step": step}},
            "task": {"task_id": "run-1", "goal": "private-sentinel", "status": "in_progress"},
        })
    return path, store


def test_rehearsal_checks_python_snapshot_writes_without_advancing_an_agent(tmp_path):
    _, store = checkpoint(tmp_path)
    previous = store.load_head_sync("private-sentinel")
    result = check(tmp_path, upgrade=True)
    assert result["stores"]["snapshots"] == {"threads": 1, "snapshots": 2, "unfinished": 1}
    assert result["verified_upgrades"] == ["snapshots"]
    assert "unfinished_work" in result["warnings"]
    assert store.load_head_sync("private-sentinel") == previous


@pytest.mark.parametrize("change", [
    "UPDATE agent_threads SET head_seq=1",
    "UPDATE snapshot_migrations SET name='unknown-version'",
    "ALTER TABLE agent_snapshots RENAME COLUMN state_blob TO unavailable",
    "CREATE TRIGGER stop_save BEFORE INSERT ON agent_snapshots BEGIN SELECT RAISE(IGNORE); END",
    "CREATE TRIGGER corrupt_save AFTER INSERT ON agent_snapshots BEGIN "
    "UPDATE agent_snapshots SET state_blob=x'FF' WHERE snapshot_id=NEW.snapshot_id; END",
])
def test_snapshot_count_can_succeed_when_an_upgrade_would_lose_data(tmp_path, change):
    path, _ = checkpoint(tmp_path)
    with closing(sqlite3.connect(path)) as db, db:
        db.execute(change)
    assert check(tmp_path)["stores"]["snapshots"]["snapshots"] == 2
    assert check(tmp_path, upgrade=True, blocked=True)["reason"] == "snapshot_upgrade_failed"

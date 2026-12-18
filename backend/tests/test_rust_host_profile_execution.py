"""Rehearse process recovery and verify managed worktree ownership on stopped profiles."""

from contextlib import closing
import sqlite3

import pytest

from artifacts import ContentAddressedArtifactStore
from coding import CodingRepository
from execution_hosts import ExecutionOwner, ExecutionRepository, ProcessRecipe
from execution_hosts.storage_ownership import StorageOwnership
from tests.test_rust_host import BINARY, ROOT
from tests.test_rust_host_profile_check import check
from tests.test_rust_host_profile_copy import transfer
from work_fabric.scope import WorkScope


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def paths(root):
    data = root / "data"
    return (str(data / "execution/execution.sqlite3"), str(data / "coding/coding.sqlite3"),
            str(data / "coding/worktrees"))


def seed(root):
    config = root / "config"
    config.mkdir(parents=True)
    (config / "llm_config.json").write_text("{}")
    with closing(StorageOwnership(*paths(root))) as storage:
        artifacts = ContentAddressedArtifactStore(str(root / "data/artifacts"))
        jobs = ExecutionRepository(path=storage.execution, artifact_store=artifacts)
        jobs.reserve_process(
            process_id="example", owner=ExecutionOwner("chat", "owner", {"chat_id": "owner"}),
            recipe=ProcessRecipe(("private-sentinel",), str(root), health_check={"kind": "process", "port": 1}),
            backend_instance_id="previous",
        )
        coding = CodingRepository(path=storage.coding)
        scope = WorkScope(chat_id="owner")
        coding.upsert_repository(
            repository_id="repo_a", root=str(root), git_dir="fixture", common_dir="fixture",
            object_format="sha1", default_branch="main", head_oid="a" * 40, branch="main",
            remotes=[], scope=scope,
        )
        coding.create_worktree_reservation(
            worktree_id="tree_a", repository_id="repo_a", root=str(root / "data/coding/worktrees/repo_a/tree_a"),
            branch="dev", base_ref="main", base_oid="a" * 40, purpose="private-sentinel", scope=scope,
        )


@pytest.mark.parametrize("interrupted", [False, True])
def test_tool_upgrade_only_settles_pending_effects_on_the_copy(tmp_path, interrupted):
    root = tmp_path.resolve() / "profile"
    seed(root)
    path = root / "data/astb/kernel-tool-receipts.sqlite3"
    path.parent.mkdir(exist_ok=True)
    with closing(sqlite3.connect(path)) as db:
        db.executescript((ROOT / "rust/runtime/src/broker/receipts/storage.sql").read_text())
        db.executemany(
            "INSERT INTO kernel_tool_admission VALUES (?,'chat','run',1,'kernel','private-sentinel','hash',1)",
            [("pending",), ("prior",)],
        )
        db.execute("INSERT INTO kernel_tool_outcome VALUES ('prior','unknown_effect','interrupted','','{}',2)")
        if interrupted:
            db.execute("CREATE TRIGGER ignore_repair BEFORE INSERT ON kernel_tool_outcome BEGIN SELECT RAISE(IGNORE); END")
        db.commit()
    report = check(root)
    assert report["stores"]["tools"] == {"admitted": 2, "unfinished": 1, "unknown_effects": 1}
    assert {"unfinished_work", "uncertain_effects"} <= set(report["warnings"])
    result = check(root, upgrade=True, blocked=interrupted)
    if interrupted:
        assert result["reason"] == "tool_upgrade_failed"
    else:
        assert "tools" in result["verified_upgrades"]
        assert result["stores"]["tools"] == report["stores"]["tools"]
    with closing(sqlite3.connect(path)) as db:
        assert db.execute("SELECT id FROM kernel_tool_outcome").fetchall() == [("prior",)]


def test_check_and_copy_report_nonportable_worktrees(tmp_path):
    root = tmp_path.resolve() / "profile Ω"
    seed(root)
    preview = check(root, upgrade=True)
    assert set(preview["verified_upgrades"]) == {"execution", "coding"}
    assert preview["stores"]["execution"]["unfinished"] == 1
    assert preview["stores"]["coding"]["bound_worktrees"] == 1
    assert {"unfinished_work", "managed_worktree_paths"} <= set(preview["warnings"])
    copy = root.parent / "copy"
    assert "managed_worktree_paths" in transfer(root, copy)["warnings"]
    assert check(copy, upgrade=True, blocked=True)["reason"] == "coding_worktree_location_conflict"
    assert check(root, copy=copy, upgrade=True, blocked=True)["reason"] == "copy_worktree_location_conflict"
    assert check(root, upgrade=True) == preview
    with closing(sqlite3.connect(paths(root)[0])) as db:
        assert db.execute("SELECT state FROM execution_process").fetchone() == ("starting",)


def test_retired_worktrees_do_not_pin_a_copy(tmp_path):
    root = tmp_path.resolve() / "profile"
    seed(root)
    with closing(sqlite3.connect(paths(root)[1])) as db, db:
        db.execute("UPDATE coding_worktree SET state='retired'")
    copy = root.parent / "trial"
    assert "managed_worktree_paths" not in transfer(root, copy)["warnings"]
    assert check(copy, upgrade=True)["stores"]["coding"]["bound_worktrees"] == 0
    assert "verified_copy" in check(root, copy=copy, upgrade=True)


def test_recovery_failure_only_touches_private_database(tmp_path):
    root = tmp_path.resolve() / "profile"
    seed(root)
    with closing(sqlite3.connect(paths(root)[0])) as db, db:
        db.execute("""CREATE TRIGGER block_recovery BEFORE UPDATE OF state ON execution_process
                      BEGIN SELECT RAISE(ABORT,'private-sentinel'); END""")
    assert check(root)["stores"]["execution"]["unfinished"] == 1
    assert check(root, upgrade=True, blocked=True)["reason"] == "execution_upgrade_failed"


def test_storage_in_use_blocks_checks_without_host_lock(tmp_path):
    root = tmp_path.resolve() / "profile"
    seed(root)
    with closing(StorageOwnership(*paths(root))):
        assert check(root, blocked=True)["reason"] == "profile_busy_or_unsafe"
    assert check(root, upgrade=True)["stores"]["execution"]["processes"] == 1


@pytest.mark.parametrize(("store", "statement", "reason"), [
    (0, "DROP TABLE execution_event", "check_execution_store"),
    (1, "DROP TABLE coding_review_file", "check_coding_store"),
    (1, "UPDATE coding_schema_migration SET version=2", "check_coding_store"),
])
def test_incompatible_store_blocks_copy_without_schema_changes(tmp_path, store, statement, reason):
    root = tmp_path.resolve() / "profile"
    seed(root)
    with closing(sqlite3.connect(paths(root)[store])) as db, db:
        db.execute(statement)
    assert check(root, blocked=True)["reason"] == reason
    dest = root.parent / "blocked"
    assert transfer(root, dest, blocked=True)["reason"] == reason
    assert not dest.exists()

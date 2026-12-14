from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import os
from pathlib import Path
import sqlite3
import sys
import tempfile
from types import SimpleNamespace

import psutil
import pytest

from artifacts import ContentAddressedArtifactStore
from coding import CodingRepository
from execution_hosts import (
    ExecutionOwner, ExecutionRepository, ExecutionUnavailable, ProcessRecipe, create_execution_runtime,
)
from execution_hosts import repository as execution_repository
from execution_hosts.storage_ownership import StorageOwnership
from work_fabric.scope import WorkScope


def paths(tmp_path):
    return (str(tmp_path / "jobs/run.sqlite3"), str(tmp_path / "repos/coding.sqlite3"),
            str(tmp_path / "other/worktrees"))


def owned(tmp_path):
    storage = StorageOwnership(*paths(tmp_path))
    try:
        return create_execution_runtime(
            path=storage.execution, storage_owner=storage, backend_instance_id="current",
        )
    except BaseException:
        storage.close()
        raise


def owner():
    return ExecutionOwner("chat", "a", WorkScope(chat_id="a", worktree_id="wt_a"))


@pytest.mark.parametrize("index", range(3))
def test_one_host_owns_each_database_and_the_worktree_root(tmp_path, index):
    first = paths(tmp_path / "first")
    other = list(paths(tmp_path / "other"))
    other[index] = first[index]
    with closing(StorageOwnership(*first)):
        with pytest.raises(OSError):
            StorageOwnership(*other)
        with closing(StorageOwnership(*paths(tmp_path / "other"))):
            pass
    with closing(StorageOwnership(*other)):
        pass


@pytest.mark.skipif(sys.platform != "darwin", reason="macOS temp root alias")
def test_macos_var_alias_uses_the_same_private_storage_locks():
    with tempfile.TemporaryDirectory(dir="/private/var/tmp") as folder:
        direct = paths(Path(folder))
        aliases = tuple(path.removeprefix("/private") for path in direct)
        with closing(StorageOwnership(*aliases)) as host:
            assert host.execution == direct[0]
            with pytest.raises(OSError):
                StorageOwnership(*direct)
        with closing(StorageOwnership(*direct)):
            pass


def test_aliases_foreign_databases_and_hardlinks_are_rejected_before_writes(tmp_path):
    execution, coding, managed = paths(tmp_path)
    with pytest.raises(ValueError):
        StorageOwnership(execution, execution, managed)
    with pytest.raises(ValueError):
        StorageOwnership(execution, coding, str(Path(execution).parent))
    Path(execution).parent.mkdir(exist_ok=True)
    with closing(sqlite3.connect(execution)) as db:
        db.execute("CREATE TABLE original(value TEXT)")
    before = Path(execution).read_bytes()
    with pytest.raises(ValueError, match="Incompatible host database"):
        StorageOwnership(execution, coding, managed)
    assert Path(execution).read_bytes() == before
    untouched = tmp_path / "other-data"
    untouched.write_bytes(b"untouched")
    Path(execution).unlink()
    for suffix in ("", "-wal", "-journal", "-shm", ".owner.lock"):
        path = Path(coding + suffix)
        path.unlink(missing_ok=True)
        if suffix:
            Path(coding).touch()
        os.link(untouched, path)
        with pytest.raises(ValueError, match="private regular"):
            StorageOwnership(*paths(tmp_path))
        path.unlink()
    assert untouched.read_bytes() == b"untouched"


@pytest.mark.skipif(os.name == "nt", reason="Windows symlink creation needs privilege")
def test_symlinked_storage_components_never_touch_the_target(tmp_path):
    external = tmp_path / "external"
    external.mkdir()
    for index in range(3):
        selection = paths(tmp_path / str(index))
        target = Path(selection[index])
        target.parent.mkdir(parents=True)
        target.symlink_to(external, target_is_directory=True)
        with pytest.raises(ValueError):
            StorageOwnership(*selection)
    assert not list(external.iterdir())


@pytest.mark.skipif(os.name == "nt", reason="Windows symlink creation needs privilege")
def test_missing_worktree_below_linked_parent_is_not_treated_as_gone(tmp_path):
    with closing(StorageOwnership(*paths(tmp_path))) as storage:
        db = CodingRepository(path=storage.coding)
        scope = WorkScope(chat_id="a")
        db.upsert_repository(
            repository_id="repo_a", root=str(tmp_path), git_dir="fixture", common_dir="fixture",
            object_format="sha1", default_branch="main", head_oid="a" * 40, branch="main",
            remotes=[], scope=scope,
        )
        parent = Path(storage.managed_root) / "repo_a"
        db.create_worktree_reservation(
            worktree_id="tree_a", repository_id="repo_a", root=str(parent / "tree_a"),
            branch="dev", base_ref="main", base_oid="a" * 40, purpose="coding", scope=scope,
        )
    with closing(StorageOwnership(*paths(tmp_path))):
        assert not parent.exists()
    external = tmp_path / "external"
    external.mkdir()
    parent.symlink_to(external, target_is_directory=True)
    with pytest.raises(ValueError, match="Unsafe storage directory"):
        StorageOwnership(*paths(tmp_path))
    assert not list(external.iterdir())
    assert db.get_worktree("tree_a").state == "creating"


def test_recovery_never_signals_or_replays_shared_process_rows(tmp_path, monkeypatch):
    path, _, _ = paths(tmp_path)
    repository = ExecutionRepository(path=path, artifact_store=ContentAddressedArtifactStore(str(tmp_path / "cas")))
    marker = tmp_path / "unexpected"
    repository.create_process(
        process_id="old", owner=owner(),
        recipe=ProcessRecipe(
            argv=(sys.executable, "-c", f"open({str(marker)!r},'w').close()"), cwd=str(tmp_path),
            restart="always", max_attempts=2,
        ), pid=12345, pid_started_at=123.125, backend_instance_id="rust",
    )
    monkeypatch.setattr(execution_repository, "_probe_pid",
                        lambda pid, _: {"pid": pid, "exists": True, "identity_matches": True})
    monkeypatch.setattr(execution_repository, "_terminate_pid_tree",
                        lambda *_: pytest.fail("attempted to signal a migrated PID"))
    runtime = owned(tmp_path)
    try:
        record = runtime.processes.get("old")
        assert record.state == "unknown_effect" and record.attempt == 1
        assert record.recovery["status"] == "pid_alive_unattached"
        assert record.recovery["terminated"] is False
        assert record.recovery["automatic_restart_suppressed"] is True
        assert runtime.repository.has_live_worktree_owner("wt_a")
        assert not marker.exists() and not runtime.processes._live
    finally:
        runtime.shutdown()


def test_concurrent_shutdown_releases_only_after_own_children_have_exited(tmp_path):
    runtime = owned(tmp_path)
    command = [sys.executable, "-I", "-c", "import time; time.sleep(25)"]
    try:
        process = runtime.processes.start(command, owner=owner(), cwd=str(tmp_path))
        terminal = runtime.terminals.open(
            argv=command, owner=owner(), cwd=str(tmp_path), force_pipe_fallback=True,
        )
        children = [psutil.Process(row.pid) for row in (process, terminal)]
        with pytest.raises(OSError):
            StorageOwnership(*paths(tmp_path))
        with ThreadPoolExecutor(max_workers=2) as pool:
            list(pool.map(lambda _: runtime.shutdown(), range(2)))
        assert all(not child.is_running() for child in children)
        with closing(StorageOwnership(*paths(tmp_path))):
            pass
    finally:
        runtime.shutdown()


def test_unsettled_shutdown_holds_ownership_until_retry(tmp_path, monkeypatch):
    runtime = owned(tmp_path)
    try:
        with monkeypatch.context() as patch:
            patch.setattr(runtime.processes, "_watchers", {"pending": object()})
            with pytest.raises(ExecutionUnavailable):
                runtime.shutdown()
            with pytest.raises(OSError):
                StorageOwnership(*paths(tmp_path))
    finally:
        runtime.shutdown()
    with closing(StorageOwnership(*paths(tmp_path))):
        pass


def test_failed_host_boot_releases_the_execution_guard(tmp_path, monkeypatch):
    import host_runtime_builder

    def interrupted(_host, startup):
        runtime = owned(tmp_path)
        startup.callback(runtime.shutdown)
        raise RuntimeError("fixture failed after execution admission")

    monkeypatch.setattr(host_runtime_builder, "_install_host_runtime", interrupted)
    with pytest.raises(RuntimeError, match="fixture failed"):
        host_runtime_builder.install_host_runtime(SimpleNamespace())
    with closing(StorageOwnership(*paths(tmp_path))):
        pass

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
from execution_hosts import service as execution_service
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


def stored(tmp_path):
    return ExecutionRepository(
        path=paths(tmp_path)[0], artifact_store=ContentAddressedArtifactStore(str(tmp_path / "cas")),
    )


def stale_row(tmp_path, kind, *, state="running", pid=12345, birth=123.125,
              recovery=None, health=None):
    db = stored(tmp_path)
    fields = dict(owner=owner(), pid=pid, pid_started_at=birth, backend_instance_id="rust")
    if kind == "terminal":
        db.create_terminal(
            terminal_id="old", cwd=str(tmp_path), profile="fixture", transport="pipe_fallback",
            cols=80, rows=24, capabilities={}, **fields,
        )
        db.transition_terminal("old", state, exit_code=7, recovery=recovery)
    else:
        db.create_process(
            process_id="old", recipe=ProcessRecipe(argv=("fixture",), cwd=str(tmp_path)), **fields,
        )
        db.transition_process("old", state, exit_code=7, recovery=recovery, health=health)
    return db


def no_action(*args, **kwargs):
    pytest.fail("must not signal, replay, or probe an unowned process")


@pytest.mark.parametrize("kind", ["terminal", "process"])
@pytest.mark.parametrize("evidence", [
    {"dispatch_unconfirmed": True},
    {"cleanup_error": "exit unverified"},
])
def test_rollback_preserves_unresolved_tree_even_after_leader_exit(
    tmp_path, kind, evidence, monkeypatch,
):
    recovery = {"status": "ownership_unconfirmed", "dispatch_reserved": True, **evidence}
    db = stale_row(tmp_path, kind, recovery=recovery)
    db.reconcile_stale_backends(
        "python", pid_probe=lambda pid, _: {"pid": pid, "identity_matches": True, "exists": True},
        pid_terminator=no_action,
    )
    monkeypatch.setattr(execution_repository, "_probe_pid", no_action)
    reopened = stored(tmp_path)
    record = getattr(reopened, f"get_{kind}")("old")
    assert record.state == "unknown_effect" and record.exit_code == 7
    assert recovery.items() <= record.recovery.items()
    assert not reopened.has_live_worktree_owner("wt_b")
    assert reopened.has_live_worktree_owner("wt_a")
    assert reopened.reconcile_stale_backends("later") == {"processes": [], "terminals": []}
    assert getattr(reopened, f"get_{kind}")("old") == record


@pytest.mark.parametrize(("state", "health"), [
    ("running", {"leader_alive": False, "owned_descendant_count": 2}),
    ("healthy", {"leader_alive": False}),
    ("terminating", {"owned_descendant_count": None, "tree_liveness_error": "denied"}),
    ("restarting", {"status": "unchecked"}),
])
def test_rollback_startup_retains_process_tree_evidence(tmp_path, state, health, monkeypatch):
    stale_row(tmp_path, "process", state=state, health=health, recovery={"dispatch_activated": True})
    monkeypatch.setattr(execution_repository, "_terminate_pid_tree", no_action)
    monkeypatch.setattr(execution_repository, "_probe_pid", lambda pid, _: {
        "pid": pid, "exists": False, "identity_matches": False, "probe_error": "NotFound",
    })
    runtime = owned(tmp_path)
    try:
        record = runtime.repository.get_process("old")
        assert record.health == health and record.exit_code == 7
        assert record.recovery["dispatch_activated"] and record.recovery["automatic_restart_suppressed"]
        assert record.recovery["status"] == "ownership_unconfirmed"
        if state == "restarting":
            assert record.recovery["dispatch_unconfirmed"] is True
    finally:
        runtime.shutdown()
    assert stored(tmp_path).has_live_worktree_owner("wt_a")


@pytest.mark.parametrize("kind", ["terminal", "process"])
@pytest.mark.parametrize(("pid", "recovery", "blocked"), [
    (0, {"status": "ownership_unconfirmed"}, True),
    (12345, {"status": "pid_terminated_on_reconcile", "terminated": True}, False),
    (12345, {"status": "pid_terminated_on_reconcile", "terminated": True, "cleanup_error": "pending"}, True),
    (12345, {"status": "ownership_unconfirmed", "dispatch_unconfirmed": True}, True),
    (12345, {"process_observation": {
        "pid": 12345, "exists": False, "identity_matches": False, "probe_error": "NotFound"}}, False),
])
def test_rollback_checks_retained_unknown_effect_without_signalling(
    tmp_path, kind, pid, recovery, blocked, monkeypatch,
):
    stale_row(tmp_path, kind, pid=pid, state="unknown_effect", recovery=recovery)
    monkeypatch.setattr(execution_repository, "_probe_pid", no_action)
    monkeypatch.setattr(execution_repository, "_terminate_pid_tree", no_action)
    assert stored(tmp_path).has_live_worktree_owner("wt_a") is blocked


@pytest.mark.parametrize("kind", ["terminal", "process"])
def test_rollback_failed_probes_need_positive_exit_evidence(tmp_path, kind, monkeypatch):
    db = stale_row(tmp_path, kind)
    missing = {"pid": 12345, "exists": False, "identity_matches": False}
    denied = {**missing, "probe_error": "AccessDenied"}
    db.reconcile_stale_backends("python", pid_probe=lambda *_: denied, pid_terminator=no_action)
    db = stored(tmp_path)
    prior = getattr(db, f"get_{kind}")("old")
    assert prior.recovery["status"] == "ownership_unconfirmed"
    for observation, blocked in [
        (denied, True),
        ({}, True),
        ({**missing, "pid": 222}, True),
        ({**missing, "exists": True, "observed_started_at": 123.125}, True),
        ({**missing, "exists": True, "observed_started_at": 123.125006}, False),
        ({**missing, "probe_error": "NoSuchProcess"}, False),
        ({**missing, "probe_error": "NotFound"}, False),
    ]:
        monkeypatch.setattr(execution_repository, "_probe_pid", lambda *_: observation)
        assert db.has_live_worktree_owner("wt_a") is blocked
    assert getattr(db, f"get_{kind}")("old") == prior


@pytest.mark.parametrize(("birth", "evidence"), [
    (0, {"pid": 12345, "exists": True, "identity_matches": True}),
    (123.125, {"pid": 222, "exists": True, "identity_matches": True}),
    (123.125, {"pid": 12345, "exists": False, "identity_matches": True}),
    (123.125, {"pid": 12345, "exists": True, "identity_matches": True,
               "observed_started_at": 123.125006}),
])
def test_rollback_identity_mismatch_never_authorizes_termination(tmp_path, birth, evidence):
    db = stale_row(tmp_path, "terminal", birth=birth)
    db.reconcile_stale_backends("python", pid_probe=lambda *_: evidence, pid_terminator=no_action)
    assert db.get_terminal("old").recovery["status"] == "ownership_unconfirmed"


def test_rollback_probe_differentiates_absent_denied_and_reused_pids(tmp_path, monkeypatch):
    db = stale_row(tmp_path, "process", state="unknown_effect", recovery={"status": "ownership_unconfirmed"})

    def denied(pid):
        raise psutil.AccessDenied(pid)

    monkeypatch.setattr(psutil, "Process", denied)
    assert db.has_live_worktree_owner("wt_a")
    monkeypatch.setattr(psutil, "Process", lambda pid: SimpleNamespace(
        is_running=lambda: True, create_time=lambda: 123.125006,
    ))
    assert not db.has_live_worktree_owner("wt_a")

    def absent(pid):
        raise psutil.NoSuchProcess(pid)

    monkeypatch.setattr(psutil, "Process", absent)
    assert not db.has_live_worktree_owner("wt_a")
    assert execution_repository._probe_pid(12345, 123.125)["probe_error"] == "NotFound"


def test_rollback_terminal_reservation_without_start_never_replays(tmp_path, monkeypatch):
    db = stale_row(tmp_path, "terminal", state="starting", pid=0, birth=0,
                   recovery={"dispatch_reserved": True})
    with db._write() as conn:
        conn.execute("DELETE FROM execution_event WHERE event_type='terminal.state_changed'")
        conn.execute("""UPDATE execution_terminal SET revision=1, exit_code=NULL,
                        transport='', attachments=0 WHERE terminal_id='old'""")
        conn.execute("""UPDATE execution_event SET event_type='terminal.dispatch_reserved',
                        payload_json='{"launch_fingerprint":"reserved","initial_write_id":"input_old"}'
                        WHERE event_type='terminal.started'""")
    monkeypatch.setattr(execution_repository, "_terminate_pid_tree", no_action)
    monkeypatch.setattr(execution_service, "spawn_terminal", no_action)
    runtime = owned(tmp_path)
    try:
        record = runtime.repository.get_terminal("old")
        assert record.state == "unknown_effect"
        assert record.recovery["dispatch_unconfirmed"] and record.recovery["dispatch_reserved"]
        with pytest.raises(ExecutionUnavailable, match="predates launch receipts"):
            runtime.terminals.open(owner=owner(), cwd=str(tmp_path), terminal_id="old", argv=["fixture"])
        assert runtime.repository.has_live_worktree_owner("wt_a")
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

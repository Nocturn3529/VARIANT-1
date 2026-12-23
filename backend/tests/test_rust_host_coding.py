"""Exercise native coding jobs with isolated stores and no live recipes."""

from contextlib import closing, contextmanager
import json
import os
from pathlib import Path
import shutil
import time

import pytest

from artifacts import ContentAddressedArtifactStore
from coding import CodingRepository, GitProcess, create_coding_runtime
from coding.job_handlers import CODING_CHECK_JOB
from execution_hosts import ExecutionOwner, ExecutionRepository
from execution_hosts.storage_ownership import StorageOwnership
from tests.test_rust_host import BINARY, frame, native_session, running
from work_fabric.scope import WorkScope
from work_fabric.service import WorkService

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def jobs(ws, chat):
    ws.send(json.dumps({"type": "work:jobs", "kind": CODING_CHECK_JOB, "chat_id": "other",
                        "request_id": "checks"}))
    rows = frame(ws, "work:jobs", request_id="checks", chat_id=chat)["jobs"]
    assert all(row["scope"]["chat_id"] == chat for row in rows)
    return {row["job_id"]: row for row in rows}


def test_coding_uses_work_receipts_without_opening_generic_commands(tmp_path):
    with running(tmp_path, mode="native") as host:
        health = host.call("GET", "/health").json()["coding"]
        assert health["registered_recipes"] == 0 and health["snapshot"] == "startup"
        assert health["ready"] is health["git_available"]
        assert health["status"] == ("ok" if health["ready"] else "degraded")
        assert health["worktrees"] == health["repositories"] == health["reconciliation_errors"] == 0
        with host.ws() as ws:
            chat = native_session(ws)
            ws.send(json.dumps({"type": "work:get", "request_id": "snapshot"}))
            snapshot = frame(ws, "work:snapshot", request_id="snapshot", chat_id=chat)
            assert CODING_CHECK_JOB in snapshot["runtime"]["scheduler"]["registered_kinds"]
            for action in ("coding:get", "git:discover", "review:start", "review:run-checks",
                           "review:approve", "worktree:create"):
                ws.send(json.dumps({"type": action, "chat_id": chat, "request_id": action,
                                    "review_id": "forged", "argv": ["not-executable"]}))
                frame(ws, "error", request_id=action, error="unsupported_operation")
            assert not jobs(ws, chat)
        host.shutdown()

    work = WorkService.open(path=str(tmp_path / "data/work/work.sqlite3"))
    for job, owner, extra in (
        ("foreign", "other", {}),
        ("raw", chat, {"argv": ["not-executable"]}),
        ("unknown", chat, {}),
    ):
        work.jobs.create(CODING_CHECK_JOB, job_id=job, scope={"chat_id": owner},
                         input_manifest={"review_id": "forged", "recipes": ["absent"], **extra})
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == chat
            deadline = time.monotonic() + 12
            while time.monotonic() < deadline:
                found = jobs(ws, chat)
                assert set(found) == {"raw", "unknown"}
                if all(row["status"] == "failed" for row in found.values()):
                    break
                time.sleep(.04)
            else:
                pytest.fail(f"coding jobs failed to settle: {found}")
            for row in found.values():
                assert row["attempt"] == 1 and row["result_ref"] is None
                assert "not-executable" not in row["error"]
        host.shutdown()
    assert work.jobs.require("foreign").status == "failed"


@pytest.mark.skipif(not shutil.which("git"), reason="requires Git for disposable review discovery")
def test_interrupted_python_check_is_classified_once_and_never_replayed(tmp_path):
    # Minimal empty local checkout. No Git commands that write or contact a remote are needed.
    root = tmp_path / "empty checkout"
    git = root / ".git"
    (git / "refs/heads").mkdir(parents=True)
    (git / "objects").mkdir()
    (git / "HEAD").write_text("ref: refs/heads/main\n", encoding="ascii")
    service = create_coding_runtime(path=str(tmp_path / "data/coding/coding.sqlite3"),
                                    managed_root=str(tmp_path / "data/coding/worktrees"))
    scope = WorkScope(chat_id="fixture", branch_id="branch-a")
    repository = service.repositories.discover(str(root), scope=scope)
    review = service.review.start(repository.repository_id, scope=scope)
    check = service.repository.create_check(
        review_id=review.review_id, recipe="unregistered", argv=["not-executable"],
        head_oid=review.head_oid, status_fingerprint=review.status_fingerprint, scope=scope,
    )
    assert check.state == "running"
    for expected_count in (1, 0):
        with running(tmp_path, mode="native") as host:
            health = host.call("GET", "/health").json()["coding"]
            assert health["checks_reconciled"] == expected_count
            assert health["repositories"] == 1 and health["reconciliation_errors"] == 0
            host.shutdown()
        [saved] = service.repository.list_checks(review.review_id)
        assert saved.check_run_id == check.check_run_id
        assert saved.state == "unknown_effect" and saved.revision == check.revision + 1
        assert not saved.log_ref and saved.exit_code is None


def test_startup_reports_unavailable_repository_without_disclosing_its_path(tmp_path):
    missing = tmp_path / "sensitive fixture name"
    repository = CodingRepository(path=str(tmp_path / "data/coding/coding.sqlite3"))
    repository.upsert_repository(
        repository_id="private-id", root=str(missing), git_dir=str(missing / ".git"),
        common_dir=str(missing / ".git"), object_format="sha1", default_branch="main",
        head_oid="a" * 40, branch="main", remotes=[], scope=WorkScope(chat_id="private-owner"),
    )
    with running(tmp_path, mode="native") as host:
        health = host.call("GET", "/health").json()["coding"]
        assert not health["ready"] and health["status"] == "degraded"
        assert health["repositories"] == 1 and health["reconciliation_errors"] == 1
        assert health["worktrees"] == health["worktrees_reconciled"] == 0
        public = json.dumps(health)
        assert all(piece not in public for piece in (missing.name, "private-id", "private-owner",
                                                    "database", "managed_root", "repository root missing"))
        assert host.call("GET", "/health").json()["coding"] == health
        host.shutdown()
    assert not missing.exists()


@contextmanager
def python_profile(profile):
    data = profile / "data"
    with closing(StorageOwnership(
        str(data / "execution/execution.sqlite3"), str(data / "coding/coding.sqlite3"),
        str(data / "coding/worktrees"),
    )) as storage:
        artifacts = ContentAddressedArtifactStore(str(data / "astb/artifacts"))
        execution = ExecutionRepository(path=storage.execution, artifact_store=artifacts)
        coding = create_coding_runtime(
            path=storage.coding, managed_root=storage.managed_root,
            process_owned=execution.has_live_worktree_owner, artifact_store=artifacts,
        )
        try:
            yield coding, execution
        finally:
            coding.shutdown()


@pytest.fixture
def disposable_git(tmp_path, monkeypatch):
    executable = shutil.which("git")
    if not executable:
        pytest.skip("requires Git for a local linked checkout")
    root = tmp_path.resolve()
    template = root / "empty-template"
    template.mkdir()
    for key in tuple(os.environ):
        if key.upper().startswith("GIT_"):
            monkeypatch.delenv(key)
    for key, value in {
        "HOME": str(root), "USERPROFILE": str(root), "XDG_CONFIG_HOME": str(root),
        "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1", "GIT_ATTR_NOSYSTEM": "1",
        "GIT_TEMPLATE_DIR": str(template), "GIT_ALLOW_PROTOCOL": "", "GIT_NO_LAZY_FETCH": "1",
        "GIT_CEILING_DIRECTORIES": str(root), "GIT_AUTHOR_NAME": "Fixture",
        "GIT_COMMITTER_NAME": "Fixture", "GIT_AUTHOR_EMAIL": "fixture@example.invalid",
        "GIT_COMMITTER_EMAIL": "fixture@example.invalid",
    }.items():
        monkeypatch.setenv(key, value)
    git = GitProcess(executable=executable, timeout_s=10)

    def local(directory, *args):
        assert directory.resolve().is_relative_to(root)
        return git.run(str(directory), ["-c", "protocol.allow=never", *args],
                       mutating=args[0] in {"init", "add", "commit"}).text

    return local


def test_unregistered_checkout_is_counted_as_orphaned_and_preserved(tmp_path, disposable_git):
    project = tmp_path / "project"
    project.mkdir()
    disposable_git(project, "init", "-b", "main")
    disposable_git(project, "commit", "--no-gpg-sign", "--allow-empty", "-m", "base")
    scope = WorkScope(chat_id="fixture")
    with python_profile(tmp_path) as (coding, _):
        repository = coding.repositories.discover(str(project), scope=scope)
        slot = Path(coding.worktrees.managed_root) / repository.repository_id / "wt_incomplete"
        slot.mkdir(parents=True)
        (slot / "unverified.txt").write_bytes(b"keep this")
        reserved = coding.repository.create_worktree_reservation(
            worktree_id=slot.name, repository_id=repository.repository_id, root=str(slot),
            branch="incomplete", base_ref="HEAD", base_oid=repository.head_oid,
            purpose="coding", scope=scope.with_updates(worktree_id=slot.name),
        )
    with running(tmp_path, mode="native") as host:
        health = host.call("GET", "/health").json()["coding"]
        assert health["git_available"] and not health["ready"] and health["status"] == "degraded"
        assert health["orphaned_worktrees"] == health["worktrees"] == 1
        assert health["reconciliation_errors"] == 0
        assert slot.name not in json.dumps(health)
        host.shutdown()
    with python_profile(tmp_path) as (coding, _):
        assert coding.repository.get_worktree(reserved.worktree_id).state == "orphaned"
    assert (slot / "unverified.txt").read_bytes() == b"keep this"


def test_python_linked_checkout_preserves_dirty_unpushed_work_and_owner_on_native_restart(
    tmp_path, disposable_git,
):
    git = disposable_git
    project = tmp_path / "private project Ω"
    project.mkdir()
    git(project, "init", "-b", "main")
    (project / "notes.txt").write_bytes(b"base\n")
    git(project, "add", "--", "notes.txt")
    git(project, "commit", "--no-gpg-sign", "-m", "base")
    base = git(project, "rev-parse", "HEAD")
    scope = WorkScope(chat_id="isolated-fixture", branch_id="test-branch")
    with python_profile(tmp_path) as (coding, execution):
        repository = coding.repositories.discover(str(project), scope=scope)
        linked = coding.worktrees.create(
            repository.repository_id, scope=scope, branch="fixture/only",
            expected_head_oid=base, idempotency_key="original-create",
        )
        tree = Path(linked.root)
        assert tree.resolve().is_relative_to((tmp_path / "data/coding/worktrees").resolve())
        assert (tree / ".git").is_file()
        (tree / "notes.txt").write_bytes(b"unpublished\n")
        git(tree, "add", "--", "notes.txt")
        git(tree, "commit", "--no-gpg-sign", "-m", "local only")
        unpublished = git(tree, "rev-parse", "HEAD")
        assert unpublished != base
        (tree / "notes.txt").write_bytes(b"uncommitted\n")
        (tree / "untracked.txt").write_bytes(b"untracked\n")
        registration = (tree / ".git").read_bytes()
        original_ops = coding.repository.list_operations(worktree_id=linked.worktree_id)
        assert len(original_ops) == 1 and original_ops[0]["state"] == "succeeded"
        execution.create_terminal(
            terminal_id="pending", owner=ExecutionOwner("chat", scope.chat_id, linked.scope),
            profile="fixture", cwd=str(tree), cols=80, rows=24, transport="pipe_fallback",
            capabilities={}, pid=0, pid_started_at=0, backend_instance_id="python-fixture",
        )
        pending = execution.transition_terminal(
            "pending", "starting", recovery={"dispatch_reserved": True},
        )

    for _ in range(2):
        with running(tmp_path, mode="native") as host:
            health = host.call("GET", "/health").json()["coding"]
            assert health["ready"] and health["git_available"] and health["status"] == "ok"
            assert health["repositories"] == health["worktrees"] == health["worktrees_reconciled"] == 1
            assert health["orphaned_worktrees"] == health["reconciliation_errors"] == 0
            assert project.name not in json.dumps(health)
            host.shutdown()
        with python_profile(tmp_path) as (coding, execution):
            recovered = coding.repository.get_worktree(linked.worktree_id)
            assert recovered.revision == linked.revision + 1 and recovered.scope == linked.scope
            assert recovered.state == "active" and recovered.dirty and recovered.head_oid == unpublished
            assert recovered.branch == "fixture/only"
            terminal = execution.get_terminal("pending")
            assert terminal.state == "unknown_effect" and terminal.revision == pending.revision + 1
            assert terminal.recovery["dispatch_unconfirmed"] and not terminal.recovery["terminated"]
            assert execution.has_live_worktree_owner(linked.worktree_id)
            assert coding.startup()["errors"] == []
            assert coding.repository.get_worktree(linked.worktree_id) == recovered
            assert coding.repository.list_operations(worktree_id=linked.worktree_id) == original_ops
            assert git(tree, "rev-parse", "HEAD") == unpublished
            assert git(project, "rev-parse", "HEAD") == base
            assert (project / "notes.txt").read_bytes() == b"base\n"
            assert (tree / ".git").read_bytes() == registration
            assert (tree / "notes.txt").read_bytes() == b"uncommitted\n"
            assert (tree / "untracked.txt").read_bytes() == b"untracked\n"

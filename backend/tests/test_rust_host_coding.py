"""Exercise native coding jobs with isolated stores and no live recipes."""

import json
import shutil
import time

import pytest

from coding import create_coding_runtime
from coding.job_handlers import CODING_CHECK_JOB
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
        assert host.call("GET", "/health").json()["coding"] == {"ready": True, "registered_recipes": 0}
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
    for _ in range(2):
        with running(tmp_path, mode="native") as host:
            host.shutdown()
        [saved] = service.repository.list_checks(review.review_id)
        assert saved.check_run_id == check.check_run_id
        assert saved.state == "unknown_effect" and saved.revision == check.revision + 1
        assert not saved.log_ref and saved.exit_code is None

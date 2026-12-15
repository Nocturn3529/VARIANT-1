"""Rehearse pending Work ownership on a stopped copy without dispatching a job."""

from contextlib import closing
import sqlite3

import pytest

from tests.test_rust_host import BINARY
from tests.test_rust_host_child_ownership import native_job
from tests.test_rust_host_profile_check import check
from tests.test_rust_host_profile_copy import transfer
from work_fabric.service import WorkService

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")

INSTALL = "inference.runtime.install.v1"
RECIPE = "inference.runtime.recipe.launch.v1"
EXTENSION = "extension.package.v2"
CHILD = "child.execute.v1"
FUTURE = 4102444800


@pytest.fixture
def stopped(tmp_path):
    root = tmp_path / "original Ω"
    path = root / "data/work/work.sqlite3"
    path.parent.mkdir(parents=True)
    service = WorkService.open(str(path), worker_id="fixture")
    yield root, path, service
    assert not service.scheduler.running


def counts(*, queued=0, retry=0, continuation=0, held=0):
    return dict(queued=queued, retry=retry, continuation=continuation, held=held)


def review(root):
    result = check(root, upgrade=True)
    assert result["warnings"].count("review_job_ownership") == 1
    return result["work_recovery"]["host_review"]


def test_old_kinds_and_unassigned_child_survive_a_stopped_copy(stopped):
    root, path, work = stopped
    for kind, owner in [(INSTALL, "inference_runtime"), (RECIPE, "inference_recipe"),
                        (EXTENSION, "extension"), (CHILD, "child")]:
        work.jobs.create(
            kind, owner_kind=owner, owner_id="private-sentinel", available_at=FUTURE,
            input_manifest={"child_id": "private-sentinel", "generation": 1},
        )
    expected = {key: counts(queued=1) for key in (
        "python_install", "python_recipe", "python_extension", "unmatched_child",
    )}
    assert "review_job_ownership" not in check(root)["warnings"]
    assert review(root) == expected
    trial = root.parent / "copy"
    assert "review_job_ownership" not in transfer(root, trial)["warnings"]
    assert review(trial) == expected
    result = check(root, copy=trial, upgrade=True)
    assert result["work_recovery"]["host_review"] == expected
    assert result["work_recovery"]["queued_jobs"] == 4
    with closing(sqlite3.connect(path)) as db:
        assert not db.execute("SELECT 1 FROM sqlite_schema WHERE name='runtime_child'").fetchone()


@pytest.mark.parametrize("status, attempts, continuing, cancel, retired, bucket", [
    ("queued", 0, False, False, False, "queued"),
    ("queued", 1, False, False, False, "retry"),
    ("queued", 1, True, False, False, "continuation"),
    ("queued", 2, True, False, False, "continuation"),
    ("queued", 2, False, False, False, "held"),
    ("queued", 1, True, True, False, "held"),
    ("queued", 0, False, False, True, "held"),
    ("leased", 1, False, False, False, "held"),
    ("running", 1, False, False, False, "held"),
    ("waiting", 1, False, False, False, "held"),
    ("paused", 0, False, False, False, "held"),
])
def test_pending_states_are_disjoint_even_if_the_queue_count_is_zero(
    stopped, status, attempts, continuing, cancel, retired, bucket,
):
    root, path, work = stopped
    work.jobs.create(EXTENSION, scope={"chat_id": "private-sentinel"}, max_attempts=2)
    with closing(sqlite3.connect(path)) as db, db:
        db.execute(
            "UPDATE work_job SET status=?,attempt=?,continuation=?,cancel_requested=?,lease_expires_at=?",
            (status, attempts, continuing, cancel, FUTURE),
        )
        if retired:
            db.execute("INSERT INTO work_retired_chat VALUES('private-sentinel', 1)")
    assert review(root) == {"python_extension": counts(**{bucket: 1})}


def test_recovery_counts_only_the_resulting_queue_and_preserves_uncertainty(stopped):
    root, path, work = stopped
    for kind in (INSTALL, RECIPE, EXTENSION, CHILD):
        work.jobs.create(
            kind, owner_id="private-sentinel", max_attempts=2,
            retry_policy={"on_lease_expiry": "retry", "base_delay_s": 600},
        )
    with closing(sqlite3.connect(path)) as db, db:
        db.execute(
            "UPDATE work_job SET status=CASE WHEN kind=? THEN 'leased' ELSE 'running' END, "
            "attempt=1,lease_owner='previous',lease_epoch=1,lease_expires_at=10", (RECIPE,),
        )
    result = check(root, upgrade=True)
    assert "uncertain_effects" in result["warnings"]
    recovered = result["work_recovery"]
    assert recovered["recovered_jobs"] == 3 and recovered["unknown_effect_jobs"] == 1
    assert recovered["queued_jobs"] == 2
    assert recovered["host_review"] == {
        "python_recipe": counts(continuation=1), "python_extension": counts(retry=1),
        "unmatched_child": counts(held=1),
    }
    with closing(sqlite3.connect(path)) as db:
        assert db.execute("SELECT status FROM work_job ORDER BY status").fetchall() == [
            ("leased",), ("running",), ("running",), ("running",),
        ]


def test_exact_assignment_is_native_but_either_identity_collision_requires_review(stopped):
    root, path, work = stopped
    native = native_job(root, "parent", work)
    assert "host_review" not in check(root, upgrade=True)["work_recovery"]
    work.jobs.create(CHILD, owner_kind="child", owner_id="child_private")
    work.jobs.create(CHILD, owner_kind="child", owner_id="other")
    assert review(root) == {"conflicting_child": counts(queued=1), "unmatched_child": counts(queued=1)}
    with closing(sqlite3.connect(path)) as db, db:
        db.execute("UPDATE work_job SET owner_id='changed' WHERE job_id=?", (native,))
    assert review(root) == {"conflicting_child": counts(queued=2), "unmatched_child": counts(queued=1)}
    with closing(sqlite3.connect(path)) as db, db:
        db.execute("UPDATE work_job SET owner_id='child_private',input_manifest_json=? WHERE job_id=?",
                   ('{"child_id":"child_private","generation":2}', native))
    assert review(root) == {"conflicting_child": counts(queued=2), "unmatched_child": counts(queued=1)}


def test_native_kinds_and_terminal_records_do_not_require_a_previous_handler(stopped):
    root, path, work = stopped
    for status in ("succeeded", "failed", "cancelled", "unknown_effect"):
        record = work.jobs.create(EXTENSION, owner_id="private-sentinel")
        with closing(sqlite3.connect(path)) as db, db:
            db.execute("UPDATE work_job SET status=? WHERE job_id=?", (status, record.job_id))
    for kind in ("extension.package.native.v2", "inference.runtime.recipe.launch.native.v1",
                 "inference.runtime.install.native.v1", "automation.execute.v1", "future.job.v1"):
        work.jobs.create(kind)
    result = check(root, upgrade=True)
    assert "review_job_ownership" not in result["warnings"]
    assert "uncertain_effects" in result["warnings"]
    assert "host_review" not in result["work_recovery"]
    assert result["work_recovery"]["queued_jobs"] == 5
    assert result["work_recovery"]["queued_automations"] == 1

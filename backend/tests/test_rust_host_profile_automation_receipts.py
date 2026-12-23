"""Count Python automation results on a stopped profile without delivering them."""

from contextlib import closing
import json
import sqlite3

import pytest

from tests.test_rust_host import BINARY
from tests.test_rust_host_profile_check import check
from tests.test_rust_host_profile_copy import transfer
from tests.test_rust_host_profile_ownership import EXTENSION, FUTURE, counts
from tests.test_rust_host_profile_payloads import conversation
from work_fabric.service import WorkService

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")

KIND = "automation.execute.v1"
REF = "artifact://sha256/" + "12ab" * 16


def pending(work, request, progress, delay=FUTURE):
    owner = "private-sentinel"
    job = work.jobs.create(
        KIND, owner_kind="automation", owner_id=owner, max_attempts=3,
        idempotency_key=f"automation:{owner}:manual:{request}",
        input_manifest={
            "task": {
                "id": owner,
                "model_route": {"mode": "cloud", "provider": "fixture", "model": "inert"},
            },
            "checkpoint_scope": "job", "trigger_source": "manual", "claim_id": "",
            "claim_kind": "", "payload": "", "cancellation_epoch": 0,
        },
    )
    repo = work.repository
    record = repo.lease_next_job("fixture", kinds=[KIND])
    assert record.job_id == job.job_id
    lease = dict(lease_owner=record.lease_owner, lease_epoch=record.lease_epoch)
    repo.start_job(job.job_id, **lease)
    repo.update_job_progress(job.job_id, progress, **lease)
    retry = repo.release_job(job.job_id, retry_delay_s=delay, **lease)
    assert retry.status == "queued" and retry.attempt == 1
    return retry


def open_store(root):
    db = root / "data/work/work.sqlite3"
    db.parent.mkdir(parents=True, exist_ok=True)
    return WorkService.open(str(db), worker_id="fixture")


def test_rehearsal_keeps_published_results_separate_from_other_retries(tmp_path):
    root = tmp_path / "original"
    conversation(root)
    work = open_store(root)
    first = pending(work, "history", {"automation_completion_ref": REF})
    pending(work, "send", {
        "automation_completion_ref": REF, "notification_started": True, "automation_finished": "ok",
    })
    pending(work, "skipped", {"automation_finished": "skipped"})
    work.jobs.create(EXTENSION, available_at=FUTURE)
    assert "review_job_ownership" not in check(root)["warnings"]
    copy = tmp_path / "copy"
    transfer(root, copy)
    other = open_store(copy)
    pending(other, "final", {"automation_finished": "completed"})
    result = check(root, history=copy, upgrade=True)
    for profile, ready in ((result, 3), (result["trial_profile"], 4)):
        report = profile["work_recovery"]
        assert report["queued_jobs"] == ready + 1
        assert report["queued_automations"] == ready
        assert report["host_review"] == {
            "python_automation": counts(retry=ready), "python_extension": counts(queued=1),
        }
        assert profile["warnings"].count("review_job_ownership") == 1
    assert first.job_id not in json.dumps(result) and REF not in json.dumps(result)
    assert work.repository.require_job(first.job_id) == first
    assert not work.scheduler.running and not other.scheduler.running


@pytest.mark.parametrize("progress", [
    {"checkpoint_scope": "job"},
    {"automation_completion_ref": REF, "notification_started": True},
    {"automation_completion_ref": REF, "native_automation_started": True},
    {"automation_completion_ref": REF, "checkpoint_scope": "shared"},
    {"automation_completion_ref": REF.upper()},
    {"automation_finished": "failed"},
])
def test_ambiguous_attempts_are_not_python_completion_receipts(tmp_path, progress):
    root = tmp_path / "original"
    work = open_store(root)
    pending(work, "unknown", progress)
    result = check(root, upgrade=True)
    assert result["work_recovery"]["queued_automations"] == 1
    assert "host_review" not in result["work_recovery"]
    assert "review_job_ownership" not in result["warnings"]
    assert not work.scheduler.running


@pytest.mark.parametrize("recovered", [False, True], ids=["during-rehearsal", "already-recovered"])
def test_unused_retry_and_scheduled_retry_have_distinct_counts(tmp_path, recovered):
    root = tmp_path / "original"
    work = open_store(root)
    repo = work.repository
    pending(work, "other", {"automation_finished": "ok"})
    retry = pending(work, "saved", {"automation_completion_ref": REF}, delay=0)
    reserved = repo.lease_next_job("fixture", kinds=[KIND])
    assert reserved.job_id == retry.job_id and reserved.attempt == 2
    with closing(sqlite3.connect(repo.path)) as db, db:
        db.execute("UPDATE work_job SET lease_expires_at=1 WHERE job_id=?", (retry.job_id,))
    if recovered:
        row, = repo.recover_expired_job_leases()
        assert row.status == "queued" and row.continuation
    prior = repo.require_job(retry.job_id)
    result = check(root, upgrade=True)
    report = result["work_recovery"]
    assert report["queued_jobs"] == report["queued_automations"] == 2
    assert report["host_review"] == {"python_automation": counts(retry=1, continuation=1)}
    assert repo.require_job(retry.job_id) == prior
    assert not work.scheduler.running


def test_expired_running_attempt_does_not_count_as_a_returnable_result(tmp_path):
    root = tmp_path / "original"
    work = open_store(root)
    repo = work.repository
    retry = pending(work, "started", {"automation_completion_ref": REF}, delay=0)
    lease = repo.lease_next_job("fixture", kinds=[KIND])
    repo.start_job(retry.job_id, lease_owner=lease.lease_owner, lease_epoch=lease.lease_epoch)
    with closing(sqlite3.connect(repo.path)) as db, db:
        db.execute("UPDATE work_job SET lease_expires_at=1 WHERE job_id=?", (retry.job_id,))
    result = check(root, upgrade=True)
    assert result["work_recovery"]["unknown_effect_jobs"] == 1
    assert "host_review" not in result["work_recovery"]
    assert "uncertain_effects" in result["warnings"]
    assert repo.require_job(retry.job_id).status == "running"

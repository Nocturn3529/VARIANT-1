"""Count saved automation results on a stopped profile without delivering them."""

from contextlib import closing
import json
import sqlite3

import pytest

from tests.host.test_host import BINARY
from tests.profiles.test_profile_check import check
from tests.profiles.test_profile_copy import transfer
from tests.profiles.test_profile_ownership import EXTENSION, FUTURE, counts
from tests.profiles.test_profile_payloads import conversation
from tests.profiles.test_profile_work import seed_job, work_store

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")

KIND = "automation.execute.v1"
REF = "artifact://sha256/" + "12ab" * 16


def pending(path, request, progress, *, status="queued", recovered=False):
    owner = "private-sentinel"
    job_id = f"job_{request}"
    plan = {
        "task": {
            "id": owner,
            "model_route": {"mode": "cloud", "provider": "fixture", "model": "inert"},
        },
        "checkpoint_scope": "job", "trigger_source": "manual", "claim_id": "",
        "claim_kind": "", "payload": "", "cancellation_epoch": 0,
    }
    prior = ("leased", "started", "progressed", "retry_scheduled")
    if recovered:
        prior += ("leased", "lease_recovered")
    with closing(sqlite3.connect(path)) as db, db:
        seed_job(db, job_id, KIND, owner_id=owner, manifest=plan, status=status,
                 max_attempts=3, available_at=FUTURE if status == "queued" else 1, prior_events=prior)
        db.execute("""
            UPDATE work_job SET idempotency_key=?, progress_json=?, continuation=?, error=?
            WHERE job_id=?
        """, (f"automation:{owner}:manual:{request}", json.dumps(progress), int(recovered),
              "job lease expired before handler start" if recovered else "", job_id))
    return job_id


def saved(path, job_id):
    with closing(sqlite3.connect(path)) as db:
        row, = db.execute("SELECT * FROM work_job WHERE job_id=?", (job_id,))
    return row


def test_rehearsal_keeps_published_results_separate_from_other_retries(tmp_path):
    root = tmp_path / "original"
    conversation(root)
    path = work_store(root)
    first = pending(path, "history", {"automation_completion_ref": REF})
    pending(path, "send", {
        "automation_completion_ref": REF, "notification_started": True, "automation_finished": "ok",
    })
    pending(path, "skipped", {"automation_finished": "skipped"})
    with closing(sqlite3.connect(path)) as db, db:
        seed_job(db, "job_extension", EXTENSION, owner_kind="extension", available_at=FUTURE)
    prior = saved(path, first)
    assert "review_job_ownership" not in check(root)["warnings"]
    copy = tmp_path / "copy"
    transfer(root, copy)
    other = work_store(copy)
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
    assert first not in json.dumps(result) and REF not in json.dumps(result)
    assert saved(path, first) == prior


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
    path = work_store(root)
    pending(path, "unknown", progress)
    result = check(root, upgrade=True)
    assert result["work_recovery"]["queued_automations"] == 1
    assert "host_review" not in result["work_recovery"]
    assert "review_job_ownership" not in result["warnings"]


@pytest.mark.parametrize("recovered", [False, True], ids=["during-rehearsal", "already-recovered"])
def test_unused_retry_and_scheduled_retry_have_distinct_counts(tmp_path, recovered):
    root = tmp_path / "original"
    path = work_store(root)
    pending(path, "other", {"automation_finished": "ok"})
    retry = pending(path, "saved", {"automation_completion_ref": REF},
                    status="queued" if recovered else "leased", recovered=recovered)
    prior = saved(path, retry)
    report = check(root, upgrade=True)["work_recovery"]
    assert report["recovered_jobs"] == (0 if recovered else 1)
    assert report["queued_jobs"] == report["queued_automations"] == 2
    assert report["host_review"] == {"python_automation": counts(retry=1, continuation=1)}
    assert saved(path, retry) == prior


def test_expired_running_attempt_does_not_count_as_a_returnable_result(tmp_path):
    root = tmp_path / "original"
    path = work_store(root)
    retry = pending(path, "started", {"automation_completion_ref": REF}, status="running")
    prior = saved(path, retry)
    result = check(root, upgrade=True)
    assert result["work_recovery"]["unknown_effect_jobs"] == 1
    assert "host_review" not in result["work_recovery"]
    assert "uncertain_effects" in result["warnings"]
    assert saved(path, retry) == prior

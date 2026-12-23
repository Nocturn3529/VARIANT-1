"""Check pending ownership separately on both sides of a history comparison."""

from contextlib import closing
import shutil
import sqlite3

import pytest

from tests.test_rust_host import BINARY
from tests.test_rust_host_profile_check import check, snapshot
from tests.test_rust_host_profile_ownership import EXTENSION, INSTALL, counts
from tests.test_rust_host_profile_payloads import conversation
from work_fabric.service import WorkService

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def queue(profile, kind):
    path = profile / "data/work/work.sqlite3"
    path.parent.mkdir(parents=True)
    service = WorkService.open(str(path), worker_id="fixture")
    service.jobs.create(kind, owner_id="private-sentinel")
    service.jobs.create(INSTALL, owner_id="private-sentinel")
    with closing(sqlite3.connect(path)) as db, db:
        db.execute(
            "UPDATE work_job SET status='running',attempt=1,lease_owner='previous',"
            "lease_epoch=1,lease_expires_at=10 WHERE kind=?", (INSTALL,),
        )
    assert not service.scheduler.running


def test_matching_history_and_counts_keep_each_hosts_queue_warning(tmp_path):
    original, trial = tmp_path / "original", tmp_path / "trial"
    conversation(original)
    shutil.copytree(original, trial)
    queue(original, EXTENSION)
    queue(trial, "extension.package.native.v2")
    before = snapshot(tmp_path)

    for source, target in ((original, trial), (trial, original)):
        report = check(source, history=target, upgrade=True)
        other = report["trial_profile"]
        assert report["verified_history"]["turns"] > 0
        assert report["verified_history"]["extended_branches"] == 0
        assert report["trial_additions"]["turns"] == 0
        assert report["stores"]["work"] == other["stores"]["work"]
        for root, side in ((source, report), (target, other)):
            work = side["work_recovery"]
            assert work["queued_jobs"] == work["unknown_effect_jobs"] == 1
            assert "uncertain_effects" in side["warnings"]
            if root == original:
                assert work["host_review"] == {"python_extension": counts(queued=1)}
                assert side["warnings"].count("review_job_ownership") == 1
            else:
                assert "host_review" not in work
                assert "review_job_ownership" not in side["warnings"]
        assert snapshot(tmp_path) == before

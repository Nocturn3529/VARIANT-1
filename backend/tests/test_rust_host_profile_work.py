"""A stopped profile can have active work with no enabled automation schedule."""

from contextlib import closing
import sqlite3

import pytest

from chat_goals import ChatGoalStore
from tests.test_rust_host import BINARY, running
from tests.test_rust_host_profile_check import check
from tests.test_rust_host_profile_copy import transfer
from work_fabric.service import WorkService


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def _leased(root):
    db = root / "data/work/work.sqlite3"
    db.parent.mkdir(parents=True, exist_ok=True)
    service = WorkService.open(str(db), worker_id="fixture")
    for index, kind in enumerate(("automation.execute.v1", "fixture.running")):
        item = service.jobs.create(
            kind, owner_kind="automation", owner_id="private-sentinel",
            max_attempts=2, available_at=1,
        )
        lease = service.repository.lease_next_job("previous", kinds=(kind,), lease_ttl_s=2, now=10)
        assert lease.job_id == item.job_id
        if index:
            service.repository.start_job(
                lease.job_id, lease_owner=lease.lease_owner, lease_epoch=lease.lease_epoch, now=10,
            )
    return db


@pytest.mark.parametrize("retired", [False, True])
def test_preflight_counts_only_goals_that_native_startup_will_pause(tmp_path, retired):
    profile = tmp_path.resolve() / "profile"
    db = profile / "data/work/work.sqlite3"
    db.parent.mkdir(parents=True)
    WorkService.open(str(db), worker_id="fixture")
    goals = ChatGoalStore(str(db))
    active, _ = goals.create("private-sentinel", "private-sentinel objective", token_budget=1234)
    paused, _ = goals.create("paused", "already paused")
    goals.transition(paused.goal_id, "paused")
    cleared, _ = goals.create("cleared", "removed")
    goals.clear(cleared.goal_id)
    if retired:
        goals.create("retired", "private-sentinel retired")
        with closing(sqlite3.connect(db)) as conn, conn:
            conn.execute("CREATE TABLE chat_goal_tombstone(chat_id TEXT PRIMARY KEY, retired_at REAL NOT NULL)")
            conn.execute("INSERT INTO chat_goal_tombstone VALUES('retired',1)")
    copy = profile.parent / "copy"
    for report in (check(profile), check(profile, upgrade=True), transfer(profile, copy)):
        assert "startup_goal_pauses" in report["warnings"]
        assert report["stores"]["work"]["active_goals"] == 1
    with running(copy, mode="native-trial") as host:
        host.shutdown()
    after = check(copy)
    assert "startup_goal_pauses" not in after["warnings"]
    assert "active_goals" not in after["stores"]["work"]
    saved = ChatGoalStore(str(copy / "data/work/work.sqlite3")).get(active.goal_id)
    assert (saved.status, saved.version, saved.token_budget) == ("paused", active.version + 1, 1234)
    assert goals.get(active.goal_id) == active


def test_rehearsal_previews_requeued_jobs_and_unknown_outcomes(tmp_path):
    profile = tmp_path.resolve() / "profile"
    db = _leased(profile)
    plain = check(profile)
    assert "enabled_automations" not in plain
    assert "startup_automation_jobs" in plain["warnings"]
    assert plain["stores"]["work"]["active_automations"] == 1
    report = check(profile, upgrade=True)
    assert report["work_recovery"] == {
        "recovered_jobs": 2, "unknown_effect_jobs": 1, "recovered_outbox_items": 0,
        "recovered_operations": 0, "queued_jobs": 1, "queued_automations": 1,
    }
    assert "uncertain_effects" in report["warnings"]
    copy = profile.parent / "copy"
    assert "startup_automation_jobs" in transfer(profile, copy)["warnings"]
    assert check(profile, copy=copy, upgrade=True)["work_recovery"] == report["work_recovery"]
    with closing(sqlite3.connect(db)) as original:
        assert original.execute("SELECT status FROM work_job ORDER BY status").fetchall() == [
            ("leased",), ("running",),
        ]


def test_failed_work_recovery_blocks_upgrade_before_dispatch(tmp_path):
    profile = tmp_path.resolve() / "profile"
    db = _leased(profile)
    with closing(sqlite3.connect(db)) as original, original:
        original.execute("""CREATE TRIGGER stop_recovery BEFORE UPDATE OF status ON work_job
            WHEN OLD.status='running' BEGIN SELECT RAISE(IGNORE); END""")
    report = check(profile)
    assert report["stores"]["work"]["unfinished"] == 2
    assert check(profile, upgrade=True, blocked=True)["reason"] == "work_upgrade_failed"
    assert check(profile) == report

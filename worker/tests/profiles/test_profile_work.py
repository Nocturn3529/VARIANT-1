"""A stopped profile can have active work with no enabled automation schedule."""

from contextlib import closing
import json
import sqlite3

import pytest

from tests.host.test_host import BINARY, ROOT, running
from tests.profiles.test_profile_check import check, snapshot
from tests.profiles.test_profile_copy import transfer


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def work_store(root):
    db = root / "data/work/work.sqlite3"
    db.parent.mkdir(parents=True, exist_ok=True)
    schema = ROOT / "rust/host/src/workspace/schema.sql"
    with closing(sqlite3.connect(db)) as conn, conn:
        conn.executescript(schema.read_text(encoding="utf-8"))
        conn.execute("INSERT OR IGNORE INTO work_schema_migration(version, applied_at) VALUES(5, 1)")
    return db


def seed_job(conn, job_id, kind, *, owner_kind="automation", owner_id="private-sentinel",
             chat_id="", manifest=None, status="queued", max_attempts=2, available_at=1,
             prior_events=()):
    scope = json.dumps({"chat_id": chat_id} if chat_id else {})
    events = ["created", *prior_events]
    leased = status in ("leased", "running")
    if leased:
        events.append("leased")
    if status == "running":
        events.append("started")
    attempt = events.count("leased")
    # Recovery appends the next aggregate version and checks it against the job revision.
    for revision, event in enumerate(events, 1):
        cursor = conn.execute("""
            INSERT INTO work_event (event_id, aggregate_kind, aggregate_id, aggregate_version,
                event_type, scope_json, actor_kind, actor_id, request_fingerprint, created_at)
            VALUES (?, 'job', ?, ?, ?, ?, 'system', 'fixture', ?, ?)
        """, (f"evt_{job_id}_{revision}", job_id, revision, f"job.{event}", scope, "e" * 64, revision))
    conn.execute("""
        INSERT INTO work_job (job_id, owner_kind, owner_id, kind, status, scope_json, chat_id,
             input_manifest_json, revision, event_cursor, lease_owner, lease_epoch, lease_expires_at,
             attempt, max_attempts, request_fingerprint, available_at, created_at,
             started_at, heartbeat_at, updated_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?, 10)
    """, (job_id, owner_kind, owner_id, kind, status, scope, chat_id, json.dumps(manifest or {}),
          len(events), cursor.lastrowid, "previous" if leased else "", attempt, 12 if leased else None,
          attempt, max_attempts, "f" * 64, available_at, 10 if status == "running" else None,
          10 if leased else None))


def _leased(root):
    db = work_store(root)
    with closing(sqlite3.connect(db)) as conn, conn:
        seed_job(conn, "job_leased", "automation.execute.v1", status="leased")
        seed_job(conn, "job_running", "fixture.running", status="running")
    return db


@pytest.mark.parametrize("retired", [False, True])
def test_preflight_counts_only_goals_that_native_startup_will_pause(tmp_path, retired):
    profile, copy = tmp_path / "profile", tmp_path / "copy"
    db = work_store(profile)
    with closing(sqlite3.connect(db)) as conn, conn:
        conn.executescript((ROOT / "rust/runtime/src/goals/schema.sql").read_text(encoding="utf-8"))
        goals = [("live", "active", None), ("paused", "paused", None), ("cleared", "active", 2)]
        if retired:
            goals.append(("retired", "active", None))
        conn.executemany("""
            INSERT INTO chat_goal(goal_id, chat_id, status, cleared_at, objective, token_budget,
                                  created_at, updated_at)
            VALUES ('goal_' || ?1, ?1, ?2, ?3, 'private-sentinel objective', 1234, 1, 1)
        """, goals)
        if retired:
            conn.execute("INSERT INTO chat_goal_tombstone VALUES('retired', 2)")
    before = snapshot(profile)
    for report in (check(profile), check(profile, upgrade=True), transfer(profile, copy)):
        assert "startup_goal_pauses" in report["warnings"]
        assert report["stores"]["work"]["active_goals"] == 1
    with running(copy, mode="native-trial") as host:
        host.shutdown()
    after = check(copy)
    assert "startup_goal_pauses" not in after["warnings"]
    assert "active_goals" not in after["stores"]["work"]
    with closing(sqlite3.connect(copy / "data/work/work.sqlite3")) as conn:
        saved = conn.execute("SELECT chat_id, status, version, token_budget FROM chat_goal").fetchall()
    assert sorted(saved) == sorted(
        (chat, "paused" if chat == "live" else state, 2 if chat == "live" else 1, 1234)
        for chat, state, _ in goals
    )
    assert snapshot(profile) == before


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

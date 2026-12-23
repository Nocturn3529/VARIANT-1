"""Offline startup checks against a temporary goal store."""

from contextlib import closing
import sqlite3

import pytest

from tests.test_chat_goals import _service, _store


def marked(store, *goals):
    with closing(sqlite3.connect(store.path)) as db, db:
        db.execute("""CREATE TABLE native_goal_activation(
            chat_id TEXT PRIMARY KEY, goal_id TEXT NOT NULL, active_since REAL NOT NULL)""")
        db.executemany(
            "INSERT INTO native_goal_activation VALUES(?,?,?)",
            [(g.chat_id, g.goal_id, g.active_since) for g in goals],
        )


@pytest.mark.asyncio
async def test_python_keeps_its_own_goal_behavior_but_waits_for_consent_on_rollback(tmp_path, monkeypatch):
    host, service = _service(tmp_path)
    store = service.store
    first, _ = store.create("native", "Summarize", request_id="prior")
    store.apply_token_delta(first.goal_id, 19)
    second, _ = store.create("python", "Keep normal startup")
    replaced, _ = store.create("replaced", "First")
    expired, _ = store.create("expired", "Old activation")
    marked(store, first, replaced, expired)
    store.transition(replaced.goal_id, "complete")
    third, _ = store.create("replaced", "Second")
    store.transition(expired.goal_id, "paused")
    store._clock.now += 5
    fourth = store.transition(expired.goal_id, "active")
    scheduled = []

    async def schedule(chat):
        scheduled.append(chat)
        return False

    monkeypatch.setattr(service, "continue_if_idle", schedule)
    await service.start()
    assert sorted(scheduled) == ["expired", "python", "replaced"]
    assert not host.launched
    assert store.current("python") == second
    assert store.current("replaced") == third
    assert store.current("expired") == fourth
    paused = store.current("native")
    assert paused.status == "paused" and paused.request_id == "prior"
    assert paused.time_used_s == 5 and paused.tokens_used == 19 and paused.submission_pending
    assert store.pause_native_goals() == 0 and store.current("native") == paused


def test_no_native_markers_leaves_python_active_goals_unchanged(tmp_path):
    store = _store(tmp_path)
    goal, _ = store.create("python", "Keep current")
    assert store.pause_native_goals() == 0
    assert store.current("python") == goal
    with closing(sqlite3.connect(store.path)) as db:
        assert not db.execute("SELECT 1 FROM sqlite_schema WHERE name='native_goal_activation'").fetchall()


def test_recovery_interruption_keeps_the_grant_for_an_atomic_retry(tmp_path):
    store = _store(tmp_path)
    a, _ = store.create("first", "Keep")
    b, _ = store.create("second", "Both")
    marked(store, a, b)
    with closing(sqlite3.connect(store.path)) as db, db:
        db.execute("""CREATE TRIGGER fail_at_retirement BEFORE DELETE ON native_goal_activation
                    BEGIN SELECT RAISE(ABORT, 'interrupted'); END""")
    with pytest.raises(sqlite3.IntegrityError, match="interrupted"):
        store.pause_native_goals()
    assert store.current("first") == a and store.current("second") == b
    with closing(sqlite3.connect(store.path)) as db, db:
        db.execute("DROP TRIGGER fail_at_retirement")
    assert store.pause_native_goals() == 2
    assert all(store.current(chat).status == "paused" for chat in ("first", "second"))

"""Python fallback must not dispatch or settle an obsolete child assignment."""

import asyncio
from contextlib import asynccontextmanager, nullcontext
from dataclasses import replace
import json
import sqlite3
from threading import RLock
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest

from session_catalog.child_assignment import CHILD_EXECUTION_JOB, ChildAssignment
from session_catalog.children import ChildSessionManager
from work_fabric.models import JobRecord
from work_fabric.scope import WorkScope


CHILD = "child-A"
SCOPE = WorkScope(chat_id="parent", workspace_id="project", workspace_revision=5, goal_id="goal")


@pytest.fixture
def assignment():
    conn = sqlite3.connect(":memory:")
    conn.row_factory = sqlite3.Row
    conn.executescript("""
        CREATE TABLE astb_child_handle (
            child_id TEXT PRIMARY KEY, child_chat_id TEXT, parent_chat_id TEXT,
            work_job_id TEXT, run_generation INTEGER, work_scope_json TEXT, status TEXT,
            deletion_state TEXT DEFAULT '', artifact_ref TEXT DEFAULT '', model_route_json TEXT DEFAULT '{}',
            outcome_run_id TEXT DEFAULT '', started_at REAL, updated_at REAL, completed_at REAL, error TEXT,
            usage_json TEXT, usage_rollup_state TEXT, usage_rollup_error TEXT,
            terminal_reason TEXT, result_text TEXT
        );
        CREATE TABLE astb_child_message (
            message_id TEXT PRIMARY KEY, child_id TEXT, direction TEXT,
            text TEXT, created_at REAL, consumed_at REAL
        );
    """)
    with conn:
        conn.execute(
            "INSERT INTO astb_child_handle (child_id, child_chat_id, parent_chat_id, "
            "work_job_id, run_generation, work_scope_json, status) VALUES (?,?,?,?,?,?,?)",
            (CHILD, "child-chat", "parent", "job-A", 2,
             json.dumps(SCOPE.with_updates(chat_id="child-chat").to_dict(include_empty=False)), "queued"),
        )
        conn.execute(
            "INSERT INTO astb_child_message VALUES ('msg',?,'parent_to_child','new',1,NULL)", (CHILD,)
        )
    job = JobRecord(
        job_id="job-A", owner_kind="child", owner_id=CHILD, kind=CHILD_EXECUTION_JOB,
        scope=SCOPE, status="running", input_manifest={"child_id": CHILD, "generation": 2},
    )
    execution = SimpleNamespace(job=job, cancellation_requested=lambda: False)

    @asynccontextmanager
    async def slot():
        yield

    manager = ChildSessionManager.__new__(ChildSessionManager)
    manager._lock = RLock()
    manager._connect = lambda: conn
    manager._clock_revision = Mock(return_value=9)
    manager._notify_committed_change = Mock()
    manager._rollup_usage = Mock()
    manager._child_model_route = Mock(return_value={})
    manager.host = SimpleNamespace(router=SimpleNamespace(bind_model_route=lambda route: nullcontext()))
    manager._execution_slot = slot
    manager._run = AsyncMock()
    try:
        yield manager, conn, execution
    finally:
        conn.close()


def update(conn, **values):
    columns = ",".join(f"{field}=?" for field in values)
    with conn:
        conn.execute(f"UPDATE astb_child_handle SET {columns} WHERE child_id=?", (*values.values(), CHILD))


@pytest.mark.parametrize("changes", [
    {"job_id": "previous"}, {"kind": "runtime_child"}, {"owner_kind": "chat"}, {"owner_id": "other"},
    {"scope": SCOPE.with_updates(chat_id="other")},
    {"scope": SCOPE.with_updates(goal_id="other")},
    {"scope": SCOPE.with_updates(workspace_revision=6)},
    {"input_manifest": {"child_id": CHILD, "generation": "2"}},
    {"input_manifest": {"child_id": CHILD, "generation": 2.0}},
    {"input_manifest": {"child_id": CHILD, "generation": 1}},
    {"input_manifest": {"child_id": CHILD}},
    {"input_manifest": {"generation": 2}},
])
async def test_wrong_job_never_binds_a_route(assignment, changes):
    manager, conn, execution = assignment
    execution.job = replace(execution.job, **changes)
    with pytest.raises(RuntimeError):
        await manager._work_handler(execution)
    manager._child_model_route.assert_not_called()
    manager._run.assert_not_awaited()
    assert manager._row(CHILD)["status"] == "queued"


@pytest.mark.parametrize("stored", [None, {}, {"chat_id": "parent"}])
async def test_preserves_parent_and_legacy_scope_and_never_replays_terminal(assignment, stored):
    manager, conn, execution = assignment
    if stored is not None:
        update(conn, work_scope_json=json.dumps(stored))
        execution.job = replace(execution.job, scope=WorkScope(chat_id="parent"))

    async def record(child_id, *, cancellation_requested, assignment):
        assert child_id == CHILD and assignment.job_id == "job-A"
        update(conn, status="completed", artifact_ref="original")

    manager._run.side_effect = record
    for _ in range(2):
        receipt = await manager._work_handler(execution)
        assert receipt.progress == {
            "phase": "complete", "child_id": CHILD, "child_status": "completed", "generation": 2,
        }
        assert receipt.result_ref == "original"
    manager._run.assert_awaited_once()
    manager._child_model_route.assert_called_once()


CHANGES = [
    {"run_generation": 3}, {"work_job_id": "job-B"}, {"deletion_state": "cleaning"},
    {"parent_chat_id": "other"}, {"child_chat_id": "other"}, {"work_scope_json": "{}"},
]


@pytest.mark.parametrize("change", CHANGES + [{"status": "cancelled"}])
async def test_change_while_waiting_for_capacity_discards_old_dispatch(assignment, change):
    manager, conn, execution = assignment

    @asynccontextmanager
    async def slot():
        update(conn, **change)
        yield

    manager._execution_slot = slot
    if change.get("status") == "cancelled":
        assert (await manager._work_handler(execution)).progress["child_status"] == "cancelled"
    else:
        with pytest.raises(RuntimeError):
            await manager._work_handler(execution)
    manager._run.assert_not_awaited()


@pytest.mark.parametrize("cancelled", [True, False])
async def test_recheck_work_authority_after_capacity_wait(assignment, cancelled):
    manager, _, execution = assignment

    def refresh():
        if not cancelled:
            execution.job = replace(execution.job, owner_id="other")
        return cancelled

    execution.cancellation_requested = refresh
    with pytest.raises(asyncio.CancelledError if cancelled else RuntimeError):
        await manager._work_handler(execution)
    manager._run.assert_not_awaited()


@pytest.mark.parametrize("change", CHANGES)
async def test_stale_claim_and_settlement_leave_replacement_untouched(assignment, change):
    manager, conn, execution = assignment
    original = ChildAssignment.bind(manager._row(CHILD), execution.job)
    update(conn, **change)
    queued = dict(manager._row(CHILD))
    with pytest.raises(RuntimeError):
        await ChildSessionManager._run(manager, CHILD, assignment=original)
    assert dict(manager._row(CHILD)) == queued
    update(conn, status="running")
    running = dict(manager._row(CHILD))
    with pytest.raises(RuntimeError):
        manager.bind_outcome_run(CHILD, 2, "obsolete", assignment=original)
    with pytest.raises(RuntimeError):
        manager._drain_messages(CHILD, assignment=original)
    with pytest.raises(RuntimeError):
        manager._ack_messages(CHILD, ["msg"], assignment=original)
    for status in ("completed", "failed", "cancelled"):
        assert not manager._finish_child(
            CHILD, assignment=original, status=status, usage={"cost_usd": 1},
            completed=10, result_text="obsolete", parent_message=True,
        )
    assert dict(manager._row(CHILD)) == running
    assert [tuple(r) for r in conn.execute("SELECT text,consumed_at FROM astb_child_message")] == [("new", None)]
    manager._clock_revision.assert_not_called()
    manager._notify_committed_change.assert_not_called()
    manager._rollup_usage.assert_not_called()


def test_matching_settlement_delivers_and_accounts_once(assignment):
    manager, conn, execution = assignment
    original = ChildAssignment.bind(manager._row(CHILD), execution.job)
    update(conn, status="running")
    manager.bind_outcome_run(CHILD, 2, "confirmed", assignment=original)
    assert manager._row(CHILD)["outcome_run_id"] == "confirmed"
    messages = manager._drain_messages(CHILD, assignment=original)
    assert [m["message_id"] for m in messages] == ["msg"]
    assert manager._ack_messages(CHILD, ["msg"], assignment=original) == 1
    for expected in (True, False):
        assert manager._finish_child(
            CHILD, assignment=original, status="completed", usage={"llm_calls": 1},
            completed=10, result_text="answer", parent_message=True,
        ) is expected
    assert json.loads(manager._row(CHILD)["usage_json"]) == {"llm_calls": 1}
    assert [r["text"] for r in conn.execute(
        "SELECT text FROM astb_child_message WHERE direction='child_to_parent'"
    )] == ["answer"]
    manager._rollup_usage.assert_called_once_with(CHILD)


async def test_replacement_result_is_never_attributed_to_old_job(assignment):
    manager, conn, execution = assignment

    async def replace_during_dispatch(*args, **kwargs):
        update(conn, run_generation=3, work_job_id="job-B", status="completed", artifact_ref="new")

    manager._run.side_effect = replace_during_dispatch
    with pytest.raises(RuntimeError):
        await manager._work_handler(execution)
    assert manager._row(CHILD)["artifact_ref"] == "new"

def test_legacy_route_recheck_before_write(assignment):
    manager, conn, execution = assignment
    row = manager._row(CHILD)
    original = ChildAssignment.bind(row, execution.job)

    def lookup(parent):
        update(conn, work_job_id="job-B")
        return {"mode": "local"}

    manager._parent_model_route = lookup
    with pytest.raises(RuntimeError):
        ChildSessionManager._child_model_route(manager, row, assignment=original)
    assert manager._row(CHILD)["model_route_json"] == "{}"


@pytest.mark.parametrize("change", [
    {"deletion_state": "cleaning"},
    {"work_scope_json": '{"chat_id":"wrong","workspace_id":"project","workspace_revision":5,"goal_id":"goal"}'},
])
async def test_inactive_or_misbound_row_is_not_dispatched(assignment, change):
    manager, conn, execution = assignment
    update(conn, **change)
    with pytest.raises(RuntimeError):
        await manager._work_handler(execution)
    manager._child_model_route.assert_not_called()
    manager._run.assert_not_awaited()

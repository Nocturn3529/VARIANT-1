"""Current Python ownership is required before stopping or cleaning a child."""

from dataclasses import replace
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest

from session_catalog.children import _child_handle_router
from tests.test_child_assignment_handoff import CHILD, SCOPE, assignment, update
from work_fabric.scope import WorkScope


@pytest.fixture
def stops(assignment):
    manager, conn, execution = assignment
    conn.execute("ALTER TABLE astb_child_handle ADD COLUMN created_at REAL DEFAULT 1")
    conn.execute("ALTER TABLE astb_child_handle ADD COLUMN project_roots_json TEXT DEFAULT '[]'")
    conn.execute("ALTER TABLE astb_child_handle ADD COLUMN deletion_error TEXT DEFAULT ''")
    job = replace(execution.job, revision=9, status="queued")
    receipt = replace(job, revision=10, cancel_requested=True, status="cancelled")
    jobs = SimpleNamespace(
        get=Mock(return_value=job),
        cancel=Mock(return_value=receipt),
        wait=AsyncMock(return_value=receipt),
    )
    scheduler = SimpleNamespace(cancel_active=Mock())
    manager.work = SimpleNamespace(jobs=jobs, scheduler=scheduler)
    manager._work_registered = True
    manager.inspect = lambda parent, child: dict(manager._row(child))
    runtime = SimpleNamespace(
        session_runtimes=SimpleNamespace(delete_child_runtime=AsyncMock()),
        kernel=SimpleNamespace(close_chat=AsyncMock()),
    )
    manager.host.require_runtime = lambda: runtime
    return manager, conn, jobs, scheduler, runtime


async def stop(manager, op):
    if op == "cancel":
        return await manager.cancel("parent", CHILD)
    if op == "tombstone":
        return await manager.cancel_chat("parent")
    return await manager.delete_chat("parent")


@pytest.mark.parametrize("op", ["cancel", "tombstone", "cleanup"])
@pytest.mark.parametrize("change", [
    None,
    {"job_id": "other"}, {"kind": "other"}, {"owner_kind": "chat"}, {"owner_id": "other"},
    {"scope": SCOPE.with_updates(chat_id="foreign")},
    {"scope": SCOPE.with_updates(goal_id="foreign")},
    {"scope": SCOPE.with_updates(workspace_revision=4)},
    {"input_manifest": {"child_id": CHILD, "generation": 1}},
    {"input_manifest": {"child_id": CHILD, "generation": "2"}},
])
async def test_other_work_is_not_cancelled_or_deleted(stops, op, change):
    manager, conn, jobs, scheduler, runtime = stops
    jobs.get.return_value = None if change is None else replace(jobs.get.return_value, **change)
    before = dict(manager._row(CHILD))
    with pytest.raises(RuntimeError):
        await stop(manager, op)
    assert dict(manager._row(CHILD)) == before
    assert conn.execute("SELECT text FROM astb_child_message").fetchone()[0] == "new"
    jobs.cancel.assert_not_called()
    jobs.wait.assert_not_awaited()
    scheduler.cancel_active.assert_not_called()
    runtime.kernel.close_chat.assert_not_awaited()
    runtime.session_runtimes.delete_child_runtime.assert_not_awaited()


@pytest.mark.parametrize("op", ["cancel", "tombstone", "cleanup"])
async def test_queued_stop_targets_exact_revision_and_legacy_owner(stops, op):
    manager, conn, jobs, scheduler, runtime = stops
    update(conn, work_scope_json="{}")
    for method in (jobs.get, jobs.cancel, jobs.wait):
        method.return_value = replace(method.return_value, scope=WorkScope(chat_id="parent"))
    await stop(manager, op)
    jobs.cancel.assert_called_once_with(
        "job-A", expected_revision=9, reason="parent chat deleted" if op == "cleanup" else "cancelled by parent",
    )
    scheduler.cancel_active.assert_called_once_with("job-A")
    if op == "cleanup":
        assert manager._row(CHILD) is None
        assert not conn.execute("SELECT 1 FROM astb_child_message").fetchall()
        jobs.wait.assert_awaited_once_with("job-A", timeout_s=10)
        runtime.session_runtimes.delete_child_runtime.assert_awaited_once_with("child-chat", parent_chat_id="parent")
    else:
        assert manager._row(CHILD)["status"] == "cancelled"
        jobs.wait.assert_not_awaited()
        if op == "tombstone":
            runtime.kernel.close_chat.assert_awaited_once_with("child-chat", reason="parent_chat_tombstoned")


@pytest.mark.parametrize("op", ["cancel", "cleanup"])
@pytest.mark.parametrize("conflict", [True, False])
async def test_conflict_or_wrong_receipt_never_interrupts_a_local_task(stops, op, conflict):
    manager, conn, jobs, scheduler, runtime = stops
    before = dict(manager._row(CHILD))
    if conflict:
        jobs.cancel.side_effect = RuntimeError("work revision changed")
    else:
        jobs.cancel.return_value = replace(jobs.cancel.return_value, job_id="other")
    with pytest.raises(RuntimeError):
        await stop(manager, op)
    jobs.cancel.assert_called_once()
    assert dict(manager._row(CHILD)) == before
    scheduler.cancel_active.assert_not_called()
    runtime.session_runtimes.delete_child_runtime.assert_not_awaited()


@pytest.mark.parametrize("op", ["cancel", "cleanup"])
async def test_replaced_before_work_request(stops, op):
    manager, conn, jobs, scheduler, runtime = stops

    def changed(job_id):
        update(conn, run_generation=3, work_job_id="job-B")
        return jobs.get.return_value

    jobs.get.side_effect = changed
    with pytest.raises(RuntimeError):
        await stop(manager, op)
    assert manager._row(CHILD)["work_job_id"] == "job-B"
    assert manager._row(CHILD)["deletion_state"] == ""
    jobs.cancel.assert_not_called()
    scheduler.cancel_active.assert_not_called()
    runtime.session_runtimes.delete_child_runtime.assert_not_awaited()


@pytest.mark.parametrize("op", ["cancel", "cleanup"])
async def test_running_stop_does_not_settle_an_assignment_replaced_while_waiting(stops, op):
    manager, conn, jobs, scheduler, runtime = stops
    update(conn, status="running")
    jobs.get.return_value = replace(jobs.get.return_value, status="running")
    jobs.cancel.return_value = replace(jobs.cancel.return_value, status="running")

    async def waiting(job_id, *, timeout_s):
        update(conn, work_job_id="job-B", run_generation=3, status="queued", deletion_state="")
        return jobs.wait.return_value

    jobs.wait.side_effect = waiting
    with pytest.raises(RuntimeError):
        await stop(manager, op)
    jobs.cancel.assert_called_once()
    scheduler.cancel_active.assert_called_once_with("job-A")
    jobs.wait.assert_awaited_once()
    runtime.session_runtimes.delete_child_runtime.assert_not_awaited()
    row = manager._row(CHILD)
    assert (row["work_job_id"], row["status"], row["deletion_state"]) == ("job-B", "queued", "")


@pytest.mark.parametrize("failed", [True, False])
async def test_old_cleanup_cannot_clear_or_mark_replacement_after_runtime_callback(stops, failed):
    manager, conn, jobs, scheduler, runtime = stops

    async def deleting(child, *, parent_chat_id):
        update(conn, work_job_id="job-C", run_generation=3, status="queued", deletion_state="")
        if failed:
            raise RuntimeError("prior cleanup failed")

    runtime.session_runtimes.delete_child_runtime.side_effect = deleting
    with pytest.raises(RuntimeError, match="cleanup remains incomplete"):
        await manager.delete_chat("parent")
    assert manager._row(CHILD)["work_job_id"] == "job-C"
    assert manager._row(CHILD)["deletion_state"] == ""
    assert conn.execute("SELECT text FROM astb_child_message").fetchone()[0] == "new"


async def test_legacy_terminal_without_job_retries_cleanup_without_a_work_call(stops):
    manager, conn, jobs, scheduler, runtime = stops
    update(conn, status="completed", work_job_id="", work_scope_json="{}")
    runtime.session_runtimes.delete_child_runtime.side_effect = [OSError("fixture failure"), True]
    with pytest.raises(RuntimeError, match="cleanup remains incomplete"):
        await manager.delete_chat("parent")
    assert manager._row(CHILD)["deletion_state"] == "failed"
    await manager.delete_chat("parent")
    assert manager._row(CHILD) is None
    jobs.get.assert_not_called()
    jobs.cancel.assert_not_called()
    scheduler.cancel_active.assert_not_called()


async def test_completed_cancel_is_idempotent(stops):
    manager, conn, jobs, scheduler, _ = stops
    update(conn, status="completed", result_text="original")
    jobs.get.return_value = replace(jobs.get.return_value, status="succeeded")
    assert (await manager.cancel("parent", CHILD))["result_text"] == "original"
    jobs.cancel.assert_not_called()
    scheduler.cancel_active.assert_not_called()


@pytest.mark.parametrize("state", ["failed", "cleaning"])
async def test_restart_cannot_replace_a_child_pending_cleanup(stops, state):
    manager, conn, jobs, scheduler, _ = stops
    update(conn, status="completed", deletion_state=state)
    with pytest.raises(RuntimeError, match="cleanup"):
        await manager.restart("parent", CHILD)
    assert manager._row(CHILD)["run_generation"] == 2
    jobs.get.assert_not_called()
    scheduler.cancel_active.assert_not_called()


@pytest.mark.parametrize("change", [{"work_job_id": "job-B"}, {"run_generation": 3}, {"work_scope_json": "{}"}])
async def test_stale_handle_cannot_cancel_a_replacement(stops, change):
    manager, conn, jobs, scheduler, _ = stops
    cancel = manager.cancel

    async def swap(*args, **kwargs):
        update(conn, **change)
        return await cancel(*args, **kwargs)

    manager.cancel = swap
    identity = {"kind": "child", "id": CHILD, "generation": 2}
    with pytest.raises(RuntimeError):
        await _child_handle_router(manager, SimpleNamespace(chat_id="parent"), identity, "cancel", {})
    jobs.cancel.assert_not_called()
    scheduler.cancel_active.assert_not_called()
    assert manager._row(CHILD)["status"] == "queued"

"""Admission and recovery checks using inert records and a fake Work queue."""

from contextlib import closing, contextmanager
from dataclasses import replace
import sqlite3
from types import SimpleNamespace
from unittest.mock import Mock

import pytest

from session_catalog.children import ChildSessionManager
from tests.test_child_assignment_handoff import CHILD, SCOPE, assignment, update
from work_fabric.scope import WorkScope


@pytest.fixture
def recovery(assignment):
    manager, conn, execution = assignment
    conn.execute("ALTER TABLE astb_child_handle ADD COLUMN created_at REAL DEFAULT 1")
    previous = replace(execution.job, status="queued")
    jobs = SimpleNamespace(
        require=Mock(return_value=previous), get=Mock(return_value=previous),
        create=Mock(return_value=replace(previous, job_id="replacement")),
    )
    work = SimpleNamespace(
        jobs=jobs, register_job_handler=Mock(),
        repository=SimpleNamespace(retired_chats=Mock(return_value=set()), retire_chats=Mock()),
    )
    manager._work_registered = False
    manager.work = None

    def reopen(*, change=None):
        with closing(sqlite3.connect(":memory:")) as snapshot:
            conn.backup(snapshot)
            snapshot.row_factory = sqlite3.Row
            first_read = iter((snapshot,))
            manager._connect = lambda: next(first_read, conn)
            if change:
                update(conn, **change)
            manager.bind_work(work)

    return manager, conn, work, reopen


@pytest.mark.parametrize("state", ["queued", "running", "interrupted"])
@pytest.mark.parametrize("existing", ["matching", "missing", "different", "wrong-scope"])
def test_saved_job_is_never_replaced_on_bind(recovery, state, existing):
    manager, conn, work, reopen = recovery
    update(conn, status=state)
    before = dict(manager._row(CHILD))
    previous = work.jobs.get.return_value
    if existing == "missing":
        work.jobs.get.return_value = None
        work.jobs.require.side_effect = LookupError("missing")
    elif existing == "different":
        work.jobs.require.return_value = work.jobs.get.return_value = replace(previous, owner_id="other")
    elif existing == "wrong-scope":
        work.jobs.require.return_value = work.jobs.get.return_value = replace(previous, scope=WorkScope())
    reopen()
    work.register_job_handler.assert_called_once()
    work.jobs.create.assert_not_called()
    assert dict(manager._row(CHILD)) == before
    manager._notify_committed_change.assert_not_called()
    if existing == "matching":
        assert manager._admit_job(CHILD) == previous.job_id
    else:
        with pytest.raises((LookupError, RuntimeError)):
            manager._admit_job(CHILD)
    work.jobs.create.assert_not_called()
    manager._run.assert_not_awaited()


@pytest.mark.parametrize("state", ["queued", "running", "interrupted"])
@pytest.mark.parametrize("legacy", [True, False])
def test_first_admission_only_for_missing_link(recovery, state, legacy):
    manager, conn, work, reopen = recovery
    update(conn, work_job_id="", status=state)
    expected = SCOPE
    if legacy:
        update(conn, work_scope_json="{}")
        expected = WorkScope(chat_id="parent")
        work.jobs.create.return_value = replace(work.jobs.create.return_value, scope=expected)
    reopen()
    assert manager._row(CHILD)["work_job_id"] == "replacement"
    assert manager._row(CHILD)["status"] == state
    work.jobs.create.assert_called_once()
    options = work.jobs.create.call_args.kwargs
    assert options["scope"] == expected
    assert options["idempotency_key"] == f"child:{CHILD}:2"
    assert options["input_manifest"] == {"child_id": CHILD, "generation": 2}
    manager._notify_committed_change.assert_called_once_with("parent", CHILD, 9)
    manager._run.assert_not_awaited()


@pytest.mark.parametrize("change", [
    {"run_generation": 3}, {"work_job_id": "new"}, {"deletion_state": "cleaning"},
    {"status": "completed"}, {"parent_chat_id": "other"}, {"child_chat_id": "elsewhere"},
    {"work_scope_json": "{}"},
])
def test_stale_startup_snapshot_cannot_admit_a_changed_child(recovery, change):
    manager, conn, work, reopen = recovery
    update(conn, work_job_id="")
    reopen(change=change)
    work.jobs.create.assert_not_called()
    manager._notify_committed_change.assert_not_called()
    assert manager._row(CHILD)["work_job_id"] == change.get("work_job_id", "")


@pytest.mark.parametrize("change", [
    {"child_chat_id": ""}, {"deletion_state": "failed"}, {"status": "cancelled"},
    {"work_scope_json": '{"chat_id":"unrelated"}'}, {"run_generation": 0},
])
def test_inactive_or_incomplete_legacy_row_never_starts(recovery, change):
    manager, conn, work, reopen = recovery
    update(conn, work_job_id="", **change)
    reopen()
    work.jobs.create.assert_not_called()
    assert manager._row(CHILD)["work_job_id"] == ""


def test_retired_parent_still_protects_assigned_descendants(recovery):
    manager, conn, work, reopen = recovery
    update(conn, child_chat_id="childchat_A")
    with conn:
        conn.execute(
            "INSERT INTO astb_child_handle (child_id,child_chat_id,parent_chat_id,"
            "work_job_id,run_generation,work_scope_json,status) "
            "VALUES ('child-B','childchat_B','childchat_A','job-B',1,'{}','queued')"
        )
    work.repository.retired_chats.return_value = {"parent"}
    reopen()
    work.repository.retire_chats.assert_called_once_with({"childchat_A"})
    work.jobs.create.assert_not_called()
    assert manager._row("child-B")["work_job_id"] == "job-B"


@pytest.mark.parametrize("wrong_owner", [True, False])
def test_wrong_receipt_or_concurrent_change_never_claims_link(recovery, wrong_owner):
    manager, conn, work, reopen = recovery
    update(conn, work_job_id="")

    def create(*args, **kwargs):
        if wrong_owner:
            return replace(work.jobs.create.return_value, owner_id="elsewhere")
        update(conn, work_job_id="other")
        return work.jobs.create.return_value

    work.jobs.create.side_effect = create
    with pytest.raises(RuntimeError):
        reopen()
    assert manager._row(CHILD)["work_job_id"] == ("" if wrong_owner else "other")
    manager._notify_committed_change.assert_not_called()


async def test_older_scope_and_saved_route_survive_explicit_dispatch(recovery):
    manager, conn, work, reopen = recovery
    bound = []

    @contextmanager
    def bind(route):
        bound.append(route)
        try:
            yield
        finally:
            bound.pop()

    async def record(child_id, **kwargs):
        assert child_id == CHILD
        assert bound == [{"provider": "fixture", "model": "saved"}]
        update(conn, status="completed")

    update(conn, work_job_id="", model_route_json='{"provider":"fixture","model":"saved"}')
    reopen()
    work.jobs.require.return_value = work.jobs.create.return_value
    manager._child_model_route = ChildSessionManager._child_model_route.__get__(manager)
    manager.host.router.bind_model_route = bind
    manager._run.side_effect = record
    job = work.jobs.require(manager._admit_job(CHILD))
    receipt = await manager._work_handler(SimpleNamespace(job=job, cancellation_requested=lambda: False))
    assert receipt.progress["generation"] == 2
    assert receipt.progress["child_status"] == "completed"
    assert not bound
    manager._run.assert_awaited_once()
    work.jobs.create.assert_called_once()


async def test_pre_chat_terminal_record_allows_local_cleanup_only(recovery):
    manager, conn, work, reopen = recovery
    conn.execute("ALTER TABLE astb_child_handle ADD COLUMN deletion_error TEXT DEFAULT ''")
    update(conn, status="completed", child_chat_id="", work_job_id="", work_scope_json="{}")
    reopen()
    await manager.delete_chat("parent")
    assert manager._row(CHILD) is None
    work.jobs.create.assert_not_called()
    work.jobs.get.assert_not_called()

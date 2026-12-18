from contextlib import closing
import copy
from dataclasses import replace
import json
import sqlite3
import threading
from types import SimpleNamespace

import pytest

from agent_engine.errors import DurableCheckpointUnavailable
from agent_engine.presets import subagent_v1
from agent_engine.runner import _authoritative_resume_snapshot, _managed_boundary_committer
from agent_engine.snapshot_store import SnapshotCursor, StoredRunSnapshot
from agent_engine.snapshot_utils import subagent_thread_id
from agent_engine.state import new_run_state
from session_catalog.child_assignment import ChildAssignment
from session_catalog.child_checkpoint import ChildCheckpoint, ChildClaim, ReplacedChildClaim
from session_catalog.children import ChildSessionManager
from work_fabric.jobs import UnknownJobEffect


def assignment(**updates):
    return {
        "parent_chat_id": "parent", "child_chat_id": "child-chat", "child_id": "child",
        "work_job_id": "job", "run_generation": 1,
        "work_scope_json": '{"chat_id":"child-chat","workspace_id":"ws","workspace_revision":1}',
        "deletion_state": "", "status": "queued", "started_at": None, "completed_at": None,
        "outcome_run_id": "", "outcome_json": "{}", "artifact_ref": "", "error": "",
        "model_route_json": "{}", "project_roots_json": "[]", "usage_json": "{}",
        "result_text": "", "terminal_reason": "", "task_text": "Check", "context_text": "one\ntwo",
        **updates,
    }


def entered(**updates):
    return assignment(**({"status": "running", "started_at": 1.0, "outcome_run_id": "run"} | updates))


def legacy_id(row):
    return subagent_thread_id(parent_thread_id=row["parent_chat_id"],
                              task=row["task_text"], instructions=row["context_text"])


class Store:
    def __init__(self):
        self.heads = {}

    async def load_head(self, thread_id):
        return copy.deepcopy(self.heads.get(thread_id))

    def save(self, key, *, run="run", chat="child-chat", workspace="ws", status="running"):
        state = new_run_state(
            source="subagent", thread_id=key, title="Check", goal="Check", run_id=run,
            work_scope={"chat_id": chat, "workspace_id": workspace, "workspace_revision": 1},
        )
        state.update(status=status, messages=[{"role": "system", "content": "saved"}],
                     worker={"route": "model_step"})
        self.heads[key] = StoredRunSnapshot(
            cursor=SnapshotCursor(key, 1, "first"), parent_snapshot_id="", run_id=run,
            source="subagent", status=status, completed_node="prepare", next_node="worker_step",
            state=state, created_at=1, updated_at=2,
        )

    async def commit_boundary(self, *args, **kwargs):
        pytest.fail("lookup must not commit")


async def select(store, row):
    return await ChildCheckpoint.select(store, ChildAssignment.capture(row), row)


async def authoritative(checkpoint):
    snap = copy.deepcopy(checkpoint.head.state)
    snap["messages"][0]["content"] = "refreshed"
    return await _authoritative_resume_snapshot(
        config=subagent_v1(), is_resume=True, resume_snap=snap, worker=True,
        snapshot_store=checkpoint,
    )


@pytest.mark.asyncio
async def test_new_assignments_do_not_share_heads_even_for_the_same_task():
    store = Store()
    fresh = await select(store, assignment())
    store.save(fresh.thread_id)
    store.save(legacy_id(assignment()))
    for change in [
        {"child_id": "another"}, {"work_job_id": "another"}, {"run_generation": 2},
        {"child_chat_id": "other", "work_scope_json": '{"chat_id":"other"}'},
        {"parent_chat_id": "other"}, {"work_scope_json": '{"workspace_id":"other"}'},
        {"task_text": "Check\none", "context_text": "two"},
    ]:
        other = await select(store, assignment(**change))
        assert other.head is None and other.thread_id != fresh.thread_id
    assert (await select(Store(), assignment())).thread_id == fresh.thread_id
    assert legacy_id(assignment()) == legacy_id(assignment(task_text="Check\none", context_text="two"))


@pytest.mark.asyncio
@pytest.mark.parametrize("legacy", [False, True])
async def test_same_owner_accepts_a_system_refresh_and_a_second_interruption(legacy):
    store = Store()
    row = entered()
    key = legacy_id(row) if legacy else (await select(store, assignment())).thread_id
    store.save(key)
    for binding in (["run", "run"] if legacy else ["admission", "run"]):
        checkpoint = await select(store, entered(outcome_run_id=binding))
        assert checkpoint.legacy is legacy
        state, _, saved = await authoritative(checkpoint)
        assert state["run_id"] == "run" and saved == store.heads[key]
        assert state["messages"][0]["content"] == "refreshed"


@pytest.mark.asyncio
@pytest.mark.parametrize("change", [
    {"outcome_run_id": ""}, {"outcome_run_id": "someone-else"},
    {"task_text": "Check\none", "context_text": "two"},
    {"work_scope_json": '{"workspace_id":"other"}'},
    {"child_chat_id": "second", "work_scope_json": '{"chat_id":"second"}'},
    {"outcome_json": '{"child_id":"child","run_id":"run","generation":2}'},
])
async def test_old_text_key_alone_never_proves_ownership(change):
    store = Store()
    store.save(legacy_id(assignment()))
    with pytest.raises(DurableCheckpointUnavailable):
        await select(store, entered(**change))


@pytest.mark.asyncio
@pytest.mark.parametrize("change", [
    {"started_at": 1.0}, {"completed_at": 1.0}, {"outcome_run_id": "existing"},
    {"outcome_json": '{"status":"completed"}'}, {"usage_json": '{"calls":1}'},
    {"terminal_reason": "finished"}, {"artifact_ref": "receipt"}, {"result_text": "prior"},
    {"error": "earlier"}, {"status": "running"}, {"status": "interrupted"},
    {"status": "running", "started_at": 1.0}, {"status": "interrupted", "started_at": 2.0},
])
async def test_ambiguous_or_missing_head_cannot_mean_a_fresh_start(change):
    with pytest.raises(DurableCheckpointUnavailable):
        await select(Store(), assignment(**change))


@pytest.mark.asyncio
@pytest.mark.parametrize("status", ["running", "completed", "cancelled", "failed"])
async def test_unused_lease_requires_an_empty_thread_through_first_commit(status):
    store = Store()
    fresh = await select(store, assignment())
    store.save(fresh.thread_id, status=status)
    with pytest.raises(DurableCheckpointUnavailable):
        await select(store, assignment())
    with pytest.raises(DurableCheckpointUnavailable):
        await _managed_boundary_committer(
            config=subagent_v1(), state={"thread_id": fresh.thread_id}, is_resume=False,
            worker=True, snapshot_store=fresh,
        )
    if status != "running":
        store.save(legacy_id(assignment()))
        with pytest.raises(DurableCheckpointUnavailable):
            await select(store, entered())


@pytest.mark.asyncio
@pytest.mark.parametrize("change", ["run", "chat", "workspace", "cursor", "gone", "source"])
async def test_replaced_checkpoint_with_identical_messages_cannot_reach_preparation(change):
    store = Store()
    key = (await select(store, assignment())).thread_id
    store.save(key)
    checkpoint = await select(store, entered())
    if change == "gone":
        del store.heads[key]
    elif change == "cursor":
        store.heads[key] = replace(store.heads[key], cursor=SnapshotCursor(key, 2, "second"))
    elif change == "source":
        store.heads[key] = replace(store.heads[key], source="automation")
    else:
        store.save(key, **{change: "other"})
    with pytest.raises(DurableCheckpointUnavailable):
        await authoritative(checkpoint)


def test_new_claim_must_still_match_before_rebinding():
    row = assignment()
    claim = ChildClaim(row, 3, "")
    current = dict(row, status="running", started_at=3)
    db = SimpleNamespace(execute=lambda *args: SimpleNamespace(fetchone=lambda: current))
    claim.check(db)
    for field in ("task_text", "context_text", "outcome_run_id", "project_roots_json", "started_at"):
        current[field] = "replacement"
        with pytest.raises(ReplacedChildClaim):
            claim.check(db)
        current[field] = row[field] if field != "started_at" else 3


@pytest.mark.asyncio
@pytest.mark.parametrize("binding", ["", "  "])
async def test_claim_without_a_bound_admission_cannot_resume(binding):
    store = Store()
    store.save((await select(store, assignment())).thread_id)
    with pytest.raises(DurableCheckpointUnavailable):
        await select(store, entered(outcome_run_id=binding))


@pytest.mark.asyncio
async def test_older_restarted_child_needs_evidence_for_this_generation():
    store = Store()
    row = entered(run_generation=2)
    store.save(legacy_id(row))
    with pytest.raises(DurableCheckpointUnavailable):
        await select(store, row)
    outcome = {"child_id": "child", "generation": 2, "run_id": "run"}
    row["outcome_json"] = json.dumps(outcome)
    state, _, _ = await authoritative(await select(store, row))
    assert state["run_id"] == "run"
    for key, stale in [("generation", 1), ("generation", 2.0), ("run_id", "old"), ("child_id", "other")]:
        row["outcome_json"] = json.dumps({**outcome, key: stale})
        with pytest.raises(DurableCheckpointUnavailable):
            await select(store, row)


@pytest.fixture
def active():
    row = entered(updated_at=1, usage_rollup_state="complete", usage_rollup_error="")
    with closing(sqlite3.connect(":memory:")) as db:
        db.row_factory = sqlite3.Row
        db.execute(f"CREATE TABLE astb_child_handle ({','.join(row)})")
        db.execute(f"INSERT INTO astb_child_handle VALUES ({','.join('?' for _ in row)})", tuple(row.values()))
        db.commit()
        manager = ChildSessionManager.__new__(ChildSessionManager)
        manager._lock = threading.RLock()
        manager._connect = lambda: db
        manager._clock_revision = lambda conn: 2
        manager._notify_committed_change = lambda *args: None
        manager._rollup_usage = lambda *args: None
        yield manager, db, ChildAssignment.capture(row), ChildClaim(row, 1, "run")


@pytest.mark.asyncio
@pytest.mark.parametrize("field", ["started_at", "outcome_run_id", "task_text", "project_roots_json"])
async def test_replaced_claim_survives_lookup_failure_and_late_binding(active, field):
    manager, db, owner, claim = active

    async def fail_read(thread):
        with db:
            db.execute(f"UPDATE astb_child_handle SET {field}=?", ("replacement",))
        raise OSError("unavailable")

    with pytest.raises(OSError, match="unavailable"):
        await ChildCheckpoint.select(SimpleNamespace(load_head=fail_read), owner, claim.row)
    prior = dict(manager._row("child"))
    with pytest.raises(UnknownJobEffect):
        manager.bind_outcome_run("child", 1, "new", assignment=owner, claim=claim)
    for status in ("failed", "completed", "cancelled"):
        assert not manager._finish_child("child", assignment=owner, claim=claim,
                                         status=status, usage={}, completed=20)
    assert dict(manager._row("child")) == prior


def test_current_claim_settles_after_recording_a_valid_outcome(active):
    manager, db, owner, claim = active
    manager.bind_outcome_run("child", 1, "inner", assignment=owner, claim=claim)
    claim.run_id = "inner"
    saved = manager.report_outcome("child-chat", "inner", status="blocked", summary="Missing file")
    assert manager._finish_child("child", assignment=owner, claim=claim,
                                 status="failed", usage={"calls": 1}, completed=20)
    row = manager._row("child")
    assert row["status"] == "failed"
    assert json.loads(row["outcome_json"]) == saved


@pytest.mark.asyncio
async def test_boundary_commits_require_the_original_thread_scope_and_saved_run():
    store = Store()
    key = (await select(store, assignment())).thread_id
    store.save(key)
    checkpoint = await select(store, entered())
    state = store.heads[key].state
    for change in [
        {"thread_id": legacy_id(assignment())}, {"source": "automation"}, {"run_id": "other"},
        {"work_scope": {"chat_id": "other"}}, {"work_scope": dict(state["work_scope"], workspace_revision=True)},
    ]:
        with pytest.raises(DurableCheckpointUnavailable):
            await checkpoint.commit_boundary({**state, **change}, expected_head_sequence=1)
    seen = []

    async def record(value, **kwargs):
        seen.append((value, kwargs))

    store.commit_boundary = record
    await checkpoint.commit_boundary(state, expected_head_sequence=1)
    assert seen == [(state, {"expected_head_sequence": 1})]

"""Check the real child admission and snapshot path up to the first model or tool call."""

from contextlib import closing
from functools import partial
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from agent_engine import runner
from agent_engine.nodes import headless_worker_prepare_node, init_run_node
from agent_engine.snapshot_utils import subagent_thread_id
from host_ports import child_worker_ports
from host_run_context import make_run_context
from tests.test_child_creation_saga import child_stack


TASK = "Review the résumé"
CONTEXT = "Compare Δ with the saved example"


class InterruptedAfterCheckpoint(BaseException):
    pass


def unexpected(*args, **kwargs):
    pytest.fail("Unexpected model, tool or compression request")


@pytest.fixture
def admission(child_stack, tmp_path, monkeypatch):
    host, manager, runtimes = child_stack
    host.config_dir = host.app_root = host.data_dir = str(tmp_path)
    host.emit_activity = AsyncMock()
    host.make_run_context = partial(make_run_context, host)
    host.tools_prompt_block = lambda *_: "ipython"
    host.new_run = lambda *_: None
    host.child_worker_ports = partial(child_worker_ports, host)
    host.require_runtime().actions = SimpleNamespace(run_headless=unexpected)
    host.require_runtime().chat = SimpleNamespace(
        approx_tokens=unexpected, ctx_compress_threshold=unexpected,
        compress_messages=unexpected, count_prompt_tokens=unexpected,
    )
    monkeypatch.setenv("VARIANT1_AGENT_SNAPSHOT_DB", str(tmp_path / "snapshots.sqlite3"))
    monkeypatch.setattr("llm_router.complete_turn", unexpected)
    prepared = []

    async def intercept(config, initial_state, runtime, *, thread_id, commit):
        state = initial_state
        state.update(await init_run_node(config)(state))
        state.update(await headless_worker_prepare_node(config, runtime)(state))
        prepared.append((state, runtime.is_resume))
        if len(prepared) == 1:
            state["messages"].extend([
                {"role": "user", "content": "Only the first child saw this."},
                {"role": "assistant", "content": "", "tool_calls": [
                    {"id": "inert", "type": "function", "function": {
                        "name": "ipython", "arguments": '{"category":"explore"}',
                    }},
                ]},
            ])
            state["worker"] = {"route": "tools", "actions": [
                {"id": "inert", "tool": "ipython", "args": {"category": "explore"}},
            ]}
            await commit("worker_step", "worker_tool", state)
        raise InterruptedAfterCheckpoint

    monkeypatch.setattr(runner, "run_headless_state_machine", intercept)

    async def dispatch(child):
        job = manager.work.jobs.require(manager._admit_job(child["child_id"]))
        return await manager._work_handler(SimpleNamespace(job=job, cancellation_requested=lambda: False))

    async def prepare(child):
        with pytest.raises(InterruptedAfterCheckpoint):
            await dispatch(child)
        return prepared[-1]

    async def restart(child):
        with closing(manager._connect()) as db, db:
            db.execute("UPDATE astb_child_handle SET status='interrupted' WHERE child_id=?",
                       (child["child_id"],))
        return await manager.restart("parent", child["child_id"], expected_generation=1)

    async def spawn():
        return await manager.spawn("parent", task=TASK, context=CONTEXT)

    return SimpleNamespace(
        manager=manager, store=runtimes.snapshot_store, refs=runtimes.repository.thread_refs,
        dispatch=dispatch, prepare=prepare, spawn=spawn, restart=restart, prepared=prepared,
    )


@pytest.mark.asyncio
@pytest.mark.parametrize("restart", [False, True], ids=["sibling", "restart"])
async def test_identical_assignment_cannot_inherit_pending_actions(admission, restart):
    first = await admission.spawn()
    original, resumed = await admission.prepare(first)
    assert not resumed
    cursor = admission.store.load_head_sync(original["thread_id"]).cursor
    other = await admission.restart(first) if restart else await admission.spawn()
    current, resumed = await admission.prepare(other)
    assert not resumed
    assert current["thread_id"] != original["thread_id"]
    assert current["run_id"] != original["run_id"]
    assert current["work_scope"]["chat_id"] == other["child_chat_id"]
    assert "Only the first child" not in str(current["messages"])
    assert current["worker"]["route"] == "model_step"
    assert not current["worker"].get("actions")
    assert admission.store.load_head_sync(original["thread_id"]).cursor == cursor
    assert current["thread_id"] in admission.refs(other["child_chat_id"])
    assert (current["thread_id"] in admission.refs(first["child_chat_id"])) == restart


@pytest.mark.asyncio
@pytest.mark.parametrize("mode", [
    "current", "missing", "legacy", "wrong_legacy_run", "legacy_restart", "legacy_restart_with_report",
])
async def test_only_proven_run_can_recover_twice(admission, mode):
    first = await admission.spawn()
    if mode.startswith("legacy_restart"):
        first = await admission.restart(first)
    original, resumed = await admission.prepare(first)
    assert not resumed
    thread = original["thread_id"]
    if mode == "missing":
        await admission.store.delete_thread(thread)
    elif mode != "current":
        legacy = subagent_thread_id(parent_thread_id="parent", task=TASK, instructions=CONTEXT)
        if thread != legacy:
            await admission.store.delete_thread(thread)
            thread = legacy
            await admission.store.commit_boundary(
                dict(original, thread_id=thread), completed_node="worker_step", next_node="worker_tool",
                expected_head_sequence=None,
            )
        if mode != "wrong_legacy_run":
            admission.manager.bind_outcome_run(first["child_id"], first["run_generation"], original["run_id"])
        if mode == "legacy_restart_with_report":
            admission.manager.report_outcome(
                first["child_chat_id"], original["run_id"], status="continuing", summary="In progress",
            )
    if mode in ("missing", "wrong_legacy_run", "legacy_restart"):
        result = await admission.dispatch(first)
        assert result.progress["child_status"] == "failed"
        assert len(admission.prepared) == 1
        return
    cursor = admission.store.load_head_sync(thread).cursor
    for _ in range(2):
        current, resumed = await admission.prepare(first)
        assert resumed
        assert current["thread_id"] == thread
        assert current["run_id"] == original["run_id"]
        assert current["work_scope"] == original["work_scope"]
        assert current["worker"]["actions"] == original["worker"]["actions"]
        assert admission.manager._row(first["child_id"])["outcome_run_id"] == current["run_id"]
    assert admission.store.load_head_sync(thread).cursor == cursor
    assert (thread in admission.refs(first["child_chat_id"])) == (mode == "current")


@pytest.mark.asyncio
@pytest.mark.parametrize("phase", ["lookup", "settlement", "unchanged"])
async def test_replaced_admission_cannot_complete_or_retry_the_job(admission, monkeypatch, phase):
    child = await admission.spawn()
    manager = admission.manager

    def replace_claim():
        with closing(manager._connect()) as db, db:
            db.execute("UPDATE astb_child_handle SET started_at=started_at+1, outcome_run_id='later' "
                       "WHERE child_id=?", (child["child_id"],))

    async def replace_then_fail(thread_id):
        replace_claim()
        raise OSError("Interrupted read")

    async def fixed_reply(**kwargs):
        if phase == "settlement":
            replace_claim()
        return {"status": "completed", "output": {"reply": "DONE: synthetic"}}

    if phase == "lookup":
        monkeypatch.setattr(admission.store, "load_head", replace_then_fail)
    monkeypatch.setattr(runner, "run_headless_state_machine", fixed_reply)
    work = manager.work
    job_id = manager._admit_job(child["child_id"])
    lease = work.repository.lease_next_job("fixture")
    assert lease.job_id == job_id
    await work.scheduler._execute(lease)
    result = work.jobs.require(job_id)
    row = manager._row(child["child_id"])
    if phase == "unchanged":
        assert result.status == "succeeded" and row["status"] == "completed"
        assert "synthetic" in row["result_text"]
    else:
        assert result.status == "unknown_effect"
        assert row["status"] == "running" and row["outcome_run_id"] == "later"
        assert row["completed_at"] is None and not row["error"] and not row["result_text"]
    assert result.attempt == 1 and result.terminal

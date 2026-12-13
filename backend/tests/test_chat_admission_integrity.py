"""Boundaries where chat ownership, completed answers and Stop must survive races."""

import asyncio
import threading
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest

import ws_dispatch
from agent_engine.sqlite_snapshot_store import SQLiteRunSnapshotStore
from agent_engine.state import new_run_state
from chat_goals import ChatGoalService, ChatGoalStore
from chat_session import ConnectionSession
from chat_sessions import build_chat_sessions
from core_invariants import inject_faults
from session_runtime import RuntimeDeleted, SessionRuntimeRegistry, SessionRuntimeRepository
from tests.support.conversation_sessions import open_sessions
from tests.test_chat_history_scope import _fork


def _socket():
    return SimpleNamespace(send_json=AsyncMock())


def _reply(socket, kind):
    return next(call.args[0] for call in socket.send_json.call_args_list if call.args[0]["type"] == kind)


@pytest.mark.asyncio
@pytest.mark.parametrize("failure", ["none", "cleanup", "after_commit"])
async def test_delete_fences_all_branches_until_the_owner_outcome(tmp_path, monkeypatch, failure):
    sessions = open_sessions(tmp_path / "sessions")
    registry = SessionRuntimeRegistry(SessionRuntimeRepository(str(tmp_path / "runtime.sqlite3")))
    sessions.bind_runtime_lifecycle(registry.ensure_runtime)
    main = sessions.create_session()
    fork = _fork(sessions, main, "", "test-fork")
    other = sessions.create_session()
    registry.ensure_runtime(fork)
    launch = Mock(side_effect=AssertionError("must not admit a turn into a closing chat"))
    runtime = SimpleNamespace(sessions=sessions, session_runtimes=registry,
                              chat=SimpleNamespace(launch_reserved_turn=launch))
    host = SimpleNamespace(require_runtime=lambda: runtime)
    entered, release = asyncio.Event(), asyncio.Event()
    for owner in (main, fork):
        registry.enqueue_input(owner, "already queued", delivery="follow_up")

    async def stop(owner):
        if owner == main:
            entered.set()
            await release.wait()
            if failure == "cleanup":
                raise OSError("cleanup failed")

    registry.register_chat_tombstone_cleanup(stop)
    if failure == "after_commit":
        monkeypatch.setattr(registry.repository, "update_continuation", Mock(side_effect=OSError()))
    deletion = asyncio.create_task(registry.tombstone_chat_owner(main, sessions))
    try:
        await asyncio.wait_for(entered.wait(), 5)
        for owner in (main, fork):
            assert registry.claim_input(owner, "follow_up", run_id="closing") is None
            socket = _socket()
            assert sessions.has_session(owner)
            await ws_dispatch.HANDLERS["chat"](
                host, socket, ConnectionSession(viewed_session_id=owner),
                {"session_id": owner, "ticket_id": "ticket-" + owner, "text": "new turn"},
            )
            assert _reply(socket, "chat:rejected")["error"] == "chat_closing"
            assert registry.repository.get_ticket("ticket-" + owner) is None
            assert await registry.reserve_run(owner) is None
            with pytest.raises(RuntimeDeleted, match="chat_closing"):
                registry.enqueue_input(owner, "late peer", delivery="follow_up")
        unaffected = registry.try_reserve_run(other)
        assert unaffected
        registry.finish_run(unaffected, status="done")
        launch.assert_not_called()
    finally:
        release.set()
        if failure == "none":
            await deletion
        else:
            with pytest.raises((OSError, RuntimeError)):
                await deletion
    for owner in (main, fork):
        assert sessions.has_session(owner) == (failure == "cleanup")
        assert registry.chat_closing(owner) == (failure != "cleanup")
        assert bool(registry.try_reserve_run(owner)) == (failure == "cleanup")


def _snapshot(path, sid, *, pending):
    state = new_run_state(source="chat", title="question", goal="question",
                          config_name="chat_task_default")
    state.update(chat_id=sid, run_id="unfinished", thread_id="unfinished",
                 graph_revision="chat.ipython.v2",
                 status="awaiting_transcript" if pending else "in_progress")
    state["task"] = {"task_id": "unfinished", "goal": "question", "model_name": "model-A",
                     "status": "in_progress"}
    state["messages"] = [{"role": "user", "content": "question"},
                         {"role": "assistant", "content": "completed answer"}]
    SQLiteRunSnapshotStore(str(path)).commit_boundary_sync(
        state, completed_node="model_step", next_node="main_finalize", expected_head_sequence=None,
    )
    return state


@pytest.mark.asyncio
@pytest.mark.parametrize("resume", [False, True])
async def test_pending_answer_blocks_manual_peer_and_goal_until_resume(server, tmp_path, monkeypatch, resume):
    host = server.APP
    runtime = host.require_runtime()
    sessions, registry = runtime.sessions, runtime.session_runtimes
    sid = sessions.create_session()
    path = tmp_path / "snapshots.sqlite3"
    monkeypatch.setenv("VARIANT1_AGENT_SNAPSHOT_DB", str(path))
    _snapshot(path, sid, pending=True)
    sessions.set_model_route(sid, {"mode": "local", "model": "model-B"})
    state, error = runtime.chat.snapshot_resume_state(sid)
    assert not error and state["status"] == "awaiting_transcript"
    run_task = AsyncMock()
    monkeypatch.setattr(runtime.chat, "run_task", run_task)
    socket = _socket()
    session = ConnectionSession(viewed_session_id=sid)
    await ws_dispatch.HANDLERS["chat"](
        host, socket, session, {"text": "next question", "ticket_id": "new-ticket"},
    )
    assert _reply(socket, "chat:rejected")["error"] == "transcript_commit_required"
    assert registry.repository.get_ticket("new-ticket") is None
    runtime.goals.store.create(sid, "Another goal", request_id="goal-request")
    assert not await runtime.goals.continue_if_idle(sid)
    assert runtime.goals.current(sid)["status"] == "active"
    ticket = registry.enqueue_input(sid, "peer input", source="peer", delivery="follow_up")
    outcome = await runtime.chat.start_next_queued_input(sid)
    assert outcome["reason"] == "transcript_commit_required"
    assert registry.repository.get_ticket(ticket.ticket_id).state == "queued"
    assert not registry.is_busy(sid)
    run_task.assert_not_awaited()
    await runtime.goals.pause_for_stop_async(sid)
    await ws_dispatch.HANDLERS["chat"](
        host, socket, session, {"resume": True} if resume else {"text": "resume"},
    )
    await session.active.turn_task
    run_task.assert_awaited_once()
    assert run_task.await_args.kwargs["resume"] is True


def test_inference_resume_uses_chat_route_and_still_rejects_changed_models(server, tmp_path, monkeypatch):
    runtime = server.APP.require_runtime()
    sid = runtime.sessions.create_session()
    path = tmp_path / "snapshots.sqlite3"
    monkeypatch.setenv("VARIANT1_AGENT_SNAPSHOT_DB", str(path))
    _snapshot(path, sid, pending=False)
    monkeypatch.setattr(server.APP, "active_model_name", lambda: "model-B")
    runtime.sessions.set_model_route(sid, {"mode": "local", "model": "model-A"})
    state, error = runtime.chat.snapshot_resume_state(sid)
    assert state and not error
    runtime.sessions.set_model_route(sid, {"mode": "local", "model": "model-C"})
    rejected, error = runtime.chat.snapshot_resume_state(sid)
    assert rejected is None and "model changed" in error


@pytest.mark.asyncio
async def test_local_route_mismatch_persists_one_question_and_completes_ticket(server, monkeypatch):
    host = server.APP
    runtime = host.require_runtime()
    sid = runtime.sessions.create_session()
    runtime.sessions.set_model_route(sid, {"mode": "local", "model": "unloaded-model-A"})
    provider = AsyncMock()
    monkeypatch.setattr(runtime.chat, "handle_chat", provider)
    session = ConnectionSession(viewed_session_id=sid)
    socket = _socket()
    message = {"text": "Which column?", "ticket_id": "mismatch-ticket",
               "attachments": [{"name": "header.txt", "kind": "text", "text": "PRIVATE_BODY"}]}
    await ws_dispatch.HANDLERS["chat"](host, socket, session, message)
    await session.active.turn_task
    provider.assert_not_awaited()
    assert _reply(socket, "done")["durable"] is True
    reopened = build_chat_sessions(path=runtime.sessions.repository.path)
    rows = reopened.get_session(sid)["messages"]
    assert len(rows) == 2 and rows[0]["text"] == "Which column?"
    assert "PRIVATE_BODY" not in str(rows)
    assert rows[0]["attachments"][0]["name"] == "header.txt"
    assert "unloaded-model-A" in rows[1]["text"]
    ticket = runtime.session_runtimes.repository.get_ticket(message["ticket_id"])
    assert ticket.state == "completed" and ticket.run_id
    await ws_dispatch.HANDLERS["chat"](host, socket, session, message)
    assert _reply(socket, "chat:execution")["submission"]["status"] == "settled"
    assert len(reopened.get_session(sid)["messages"]) == 2


@pytest.mark.asyncio
@pytest.mark.parametrize("action", ["cancel", "stop_cell"])
@pytest.mark.parametrize("persistent", [False, True])
async def test_stop_reports_durable_goal_pause_and_blocks_idle_wakes(
    server, monkeypatch, action, persistent,
):
    host = server.APP
    runtime = host.require_runtime()
    sid = runtime.sessions.create_session()
    registry = runtime.session_runtimes
    socket = _socket()
    session = ConnectionSession(viewed_session_id=sid)
    registry.attach(sid, session.attachment_id, session, socket)
    admission = registry.try_reserve_run(sid, attachment_id=session.attachment_id)
    session.reserve_turn()
    session.active.runtime_admission_id = admission
    session.active.runtime_chat_id = session.active.turn_session_id = sid
    task = asyncio.create_task(asyncio.Event().wait())
    session.active.turn_task = task
    registry.bind_admission_task(admission, task)
    goals = runtime.goals
    goals.store.create(sid, "Keep going", request_id="stop-test")
    launch = Mock(side_effect=AssertionError("Stopped goal must not relaunch"))
    monkeypatch.setattr(runtime.chat, "launch_reserved_turn", launch)
    transition = goals.store.transition
    loop = asyncio.get_running_loop()
    writing = asyncio.Event()
    release = threading.Event()
    calls = 0

    def fail_pause(*args, **kwargs):
        nonlocal calls
        calls += 1
        if calls == 1:
            loop.call_soon_threadsafe(writing.set)
            assert release.wait(10), "stop did not deliver cancellation while the database was busy"
        if persistent or calls == 1:
            with inject_faults("chat_goal.before_commit"):
                return transition(*args, **kwargs)
        return transition(*args, **kwargs)

    try:
        with monkeypatch.context() as fault:
            fault.setattr(goals.store, "transition", fail_pause)
            command, message = (
                ("cancel", {"session_id": sid}) if action == "cancel"
                else ("chat:runtime:action", {"id": sid, "action": "stop_cell"})
            )
            stopping = asyncio.create_task(ws_dispatch.HANDLERS[command](host, socket, session, message))
            try:
                await asyncio.wait_for(writing.wait(), 5)
                assert task.cancelled()
                assert not await goals.continue_if_idle(sid)
            finally:
                release.set()
                await stopping
            if action == "cancel":
                reported = _reply(socket, "cancelling")["goal_pause"]
            else:
                reported = _reply(socket, "chat:runtime:action:done")["outcome"]["goal_pause"]
        assert calls == 2
        assert reported["status"] == ("failed" if persistent else "paused")
        if persistent:
            assert reported["error"] == "goal_pause_not_persisted"
        assert task.cancelling()
        await asyncio.gather(task, return_exceptions=True)
        registry.finish_run(admission, status="cancelled")
        assert not await goals.continue_if_idle(sid)
        launch.assert_not_called()
        if persistent:
            assert goals.current(sid)["status"] == "active"
            assert (await goals.pause_for_stop_async(sid))["status"] == "paused"
        reopened = ChatGoalService(host, ChatGoalStore(goals.store.path))
        assert reopened.current(sid)["status"] == "paused"
        assert not await reopened.continue_if_idle(sid)
        launch.assert_not_called()
    finally:
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)
        registry.finish_run(admission, status="cancelled")


@pytest.mark.asyncio
async def test_completed_answer_commits_after_model_change_without_running_the_model(
    server, tmp_path, monkeypatch,
):
    from agent_engine.presets import chat_task_default
    from agent_engine.runner import run_main_chat_task
    from assistant_turn import AssistantTurn
    from model_runtime import engine_manager
    from run_context import Variant1RunContext, bind_run_context
    from tests.test_agent_engine import FakePorts, SPEC
    from work_fabric.scope import WorkScope

    host = server.APP
    runtime = host.require_runtime()
    sid = runtime.sessions.create_session()
    path = tmp_path / "snapshots.sqlite3"
    monkeypatch.setenv("VARIANT1_AGENT_SNAPSHOT_DB", str(path))
    snapshots = SQLiteRunSnapshotStore(str(path))
    context = Variant1RunContext.create(
        source="chat", work_scope=WorkScope(chat_id=sid), metadata={"chat_id": sid},
    )
    with bind_run_context(context):
        await run_main_chat_task(
            config=chat_task_default().with_overrides(checkpoints=True),
            text="original question", base_system="test system", full_tspec=[SPEC],
            convo_tail=[], images=[], is_resume=False, resume_snap=None,
            ports=FakePorts([AssistantTurn(text="already answered")]).build(),
            snapshot_store=snapshots,
        )
    pending = await snapshots.load_latest_for_chat(sid)
    assert pending.status == "awaiting_transcript"
    runtime.sessions.set_model_route(sid, {"mode": "local", "model": "different-model"})
    provider = Mock(side_effect=AssertionError("must not repeat a completed inference"))
    warmup = AsyncMock(side_effect=AssertionError("no model is needed to write the answer"))
    monkeypatch.setattr(host.router, "stream", provider)
    monkeypatch.setattr(engine_manager, "ensure_local_engine", warmup)
    socket = _socket()
    session = ConnectionSession(viewed_session_id=sid)
    await ws_dispatch.HANDLERS["chat"](host, socket, session, {"text": "resume"})
    await session.active.turn_task
    provider.assert_not_called()
    warmup.assert_not_awaited()
    history = runtime.sessions.get_session(sid)["messages"]
    assert [row["text"] for row in history] == ["original question", "already answered"]
    assert (await snapshots.load_latest_for_chat(sid)).status != "awaiting_transcript"

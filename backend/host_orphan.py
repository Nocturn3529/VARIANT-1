"""Durable interrupted-task recovery and chat-session projections."""

from __future__ import annotations

def orphaned_task_payload(h, chat_id: str = '') -> dict | None:
    """Orphaned main-chat payload from native durable snapshots only."""
    owner=str(chat_id or h.require_runtime().sessions.get_active() or '')
    state, _err = snapshot_resume_state(h,owner)
    if not state:
        return None
    try:
        from agent_engine.snapshot_utils import run_state_resume_summary
        from chat_turn_plan import recovery_input

        text = recovery_input(state, owner, getattr(h.require_runtime(), "session_runtimes", None))
        if text is None:
            return None
        result=run_state_resume_summary(state)
        result["goal"] = text
        if result.get('session_id') and result['session_id']!=owner:
            return None
        result['session_id']=owner
        return result if owner else None
    except Exception as e:
        print(f"[native_snapshot] orphan payload failed: {e}", flush=True)
        return None


def _superseded(sessions, sid, state):
    if not sid or not state:
        return False
    check = getattr(sessions, "has_later_turn", None)
    if not callable(check):
        return False
    run_id = state.get("run_id")
    updated = state.get("updated_at") or state.get("created_at")
    if not isinstance(run_id, str) or not run_id or type(updated) not in (float, int):
        return False
    return check(sid, run_id, updated) is True


def _terminal_already_saved(sessions, sid, state) -> bool:
    import sqlite3
    from message_context_extents import HOST_CONTEXT_EXTENTS_REVISION, strip_recorded_host_context

    verify = getattr(sessions, "contains_finished_turn", None)
    if not callable(verify) or not state or state.get("status") != "awaiting_transcript":
        return False
    try:
        output = state["output"]
        question, answer = state["messages"][-2:]
        return (
            state["chat_id"] == sid and state["thread_id"] == state["run_id"]
            and state["host_context_extents_revision"] == HOST_CONTEXT_EXTENTS_REVISION
            and output["completion_status"] == "ok" and output["snapshot_terminal_status"] == "completed"
            and output["transcript_committed"] is False and output["interrupted"] is False
            and question["role"] == "user" and answer == {"role": "assistant", "content": output["reply"]}
            and verify(sid, state["run_id"], strip_recorded_host_context(question)["content"], output["reply"])
        )
    except (OSError, TypeError, ValueError, KeyError, RuntimeError, sqlite3.Error):
        return False


def snapshot_resume_state(h, chat_id: str = ""):
    """Main-chat resume source; lookup lives in agent_engine.snapshot_utils."""
    from agent_engine.snapshot_utils import is_terminal_commit_only_state, load_main_chat_resume_state

    graph_revision = ""
    runtime_record = None
    runtime = h.require_runtime()
    sessions = runtime.sessions
    scoped_chat_id = str(chat_id or "").strip()
    thread_ids: tuple[str, ...] = ()
    try:
        if not scoped_chat_id:
            scoped_chat_id = str(sessions.get_active() or "")
        record = (
            runtime.session_runtimes.runtime(scoped_chat_id)
            if scoped_chat_id
            else None
        )
        if record is not None:
            runtime_record = record
            graph_revision = str(record.identity.graph_revision or "")
    except Exception:
        graph_revision = ""
    if scoped_chat_id:
        import sqlite3
        from chat_turn_plan import NATIVE_REPLY_PENDING

        repository = getattr(getattr(runtime, "session_runtimes", None), "repository", None)
        owner = getattr(repository, "native_reply_owner", None)
        if callable(owner):
            try:
                pending = owner(scoped_chat_id)
                if isinstance(pending, dict):
                    head = sessions.context_head(scoped_chat_id)
                    if head and all(head[key] == pending["head"][key]
                                    for key in ("conversation_id", "branch_id", "head_node_id")):
                        return None, NATIVE_REPLY_PENDING
            except (OSError, ValueError, TypeError, KeyError, RuntimeError, sqlite3.Error):
                return None, NATIVE_REPLY_PENDING
        try:
            thread_ids = tuple(
                runtime.session_runtimes.repository.thread_refs(scoped_chat_id)
            )
        except Exception:
            thread_ids = ()
    from model_runtime.context import SessionModelRouteUnavailable, session_model_route

    route_error = ""
    try:
        route = session_model_route(sessions, scoped_chat_id, getattr(h, "router", None))
        current_model = route.get("model") or getattr(h, "active_model_name", lambda: "")()
    except SessionModelRouteUnavailable as exc:
        route_error = exc.user_message
        current_model = ""
    state, error = load_main_chat_resume_state(
        current_model=current_model,
        last_run_receipt=sessions.get_last_run_receipt(scoped_chat_id),
        current_graph_revision=graph_revision,
        current_session_capabilities=runtime_record,
        current_chat_id=scoped_chat_id,
        thread_ids=thread_ids,
    )
    if _superseded(sessions, scoped_chat_id, state):
        from chat_turn_plan import SUPERSEDED_RECOVERY

        return None, SUPERSEDED_RECOVERY
    if _terminal_already_saved(sessions, scoped_chat_id, state):
        return None, "the prior reply is already saved in this chat"
    if route_error and not is_terminal_commit_only_state(state):
        return None, route_error
    if state and scoped_chat_id:
        try:
            covered = sessions.get_stopped_context_coverage(
                scoped_chat_id, str(state.get("run_id") or "")
            )
            if covered:
                from session_projection import repair_run_state_user_context

                state = repair_run_state_user_context(
                    sessions,
                    scoped_chat_id,
                    state,
                    covered=covered,
                )
        except Exception:
            pass
    return state, error


def snapshot_follow_up_state(h, chat_id: str = ""):
    """Interrupted provider conversation for a new ordinary chat turn."""
    from agent_engine.snapshot_utils import load_main_chat_follow_up_state

    runtime = h.require_runtime()
    sessions = runtime.sessions
    scoped_chat_id = str(chat_id or "").strip()
    if not scoped_chat_id:
        scoped_chat_id = str(sessions.get_active() or "")
    thread_ids: tuple[str, ...] = ()
    if scoped_chat_id:
        try:
            thread_ids = tuple(
                runtime.session_runtimes.repository.thread_refs(scoped_chat_id)
            )
        except Exception:
            thread_ids = ()
    candidate, error = load_main_chat_follow_up_state(
        current_chat_id=scoped_chat_id,
        thread_ids=thread_ids,
        snapshot_store=runtime.session_runtimes.snapshot_store,
        last_run_receipt=sessions.get_last_run_receipt(scoped_chat_id),
    )
    if candidate and _superseded(sessions, scoped_chat_id, candidate.state):
        from chat_turn_plan import SUPERSEDED_RECOVERY

        return None, SUPERSEDED_RECOVERY
    return candidate, error


async def check_orphaned_task(h) -> None:
    orphan = orphaned_task_payload(h)
    if orphan:
        fields = {
            "task_id": str(orphan.get("task_id") or ""),
            "status": str(orphan.get("status") or ""),
            "goal": str(orphan.get("goal") or "")[:120],
            "updated_at": str(orphan.get("updated_at") or ""),
        }
        try:
            from agent_engine.snapshot_utils import log_snapshot_event
            log_snapshot_event("orphan", **fields)
        except Exception:
            print(f"[checkpoint] orphaned in-progress task id={fields['task_id']} "
                  f"goal={fields['goal']!r} status={fields['status']} "
                  f"(updated {fields['updated_at']})", flush=True)
    else:
        try:
            from agent_engine.snapshot_utils import log_snapshot_event
            log_snapshot_event("orphan_scan", result="none")
        except Exception:
            pass


def chat_sessions_msg(h) -> dict:
    """The session-list payload used by Main Deck connections."""
    sessions = h.require_runtime().sessions
    return {"type": "chat:sessions",
            "items": sessions.list_sessions(),
            "active_id": sessions.get_active()}


def viewed_chat_sid(h, session) -> str:
    """The durable chat session THIS connection reads/writes.

    Per-client sessions: each WebSocket binds its own viewed session the first
    time it needs one (first turn, or an explicit switch/new); a session switch
    in another window never changes this connection's write target. The shared
    ``active_id`` is only the default a connection adopts when it has no valid
    binding (fresh connection, or its session was deleted)."""
    sessions = h.require_runtime().sessions
    sid = getattr(session, "viewed_session_id", None)
    if sid and sessions.has_session(sid):
        return sid
    sid = sessions.get_active()
    session.viewed_session_id = sid
    return sid

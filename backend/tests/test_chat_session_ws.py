"""End-to-end check of the chat-session WebSocket protocol through the real
server dispatch loop (no LLM needed — session ops don't call the model).

Uses Starlette's TestClient WITHOUT entering its lifespan context, so the
backend's background loops (automations, events, etc.) never start.
The canonical SQL chat-session service is isolated by pytest fixtures.
"""

from __future__ import annotations

from types import SimpleNamespace

import pytest

from tests.support.websocket import receive_until

pytest.importorskip("httpx")  # TestClient needs httpx; skip cleanly if absent.

from fastapi.testclient import TestClient
from unittest.mock import AsyncMock, Mock, patch


def _request_sessions(ws):
    ws.send_json({"type": "chat:sessions"})
    return receive_until(ws, "chat:sessions")


@pytest.mark.parametrize("prior", [None, "activity"])
def test_receive_deadline_releases_the_reader_and_reports_prior_frames(prior):
    from starlette.applications import Starlette
    from starlette.routing import WebSocketRoute
    from starlette.websockets import WebSocketDisconnect

    async def echo(ws):
        await ws.accept()
        try:
            while True:
                await ws.send_json(await ws.receive_json())
        except WebSocketDisconnect:
            return

    app = Starlette(routes=[WebSocketRoute("/ws", echo)])
    with TestClient(app).websocket_connect("/ws") as ws:
        if prior:
            ws.send_json({"type": prior})
        with pytest.raises(AssertionError, match="Waiting for 'pong': timeout") as caught:
            receive_until(ws, "pong", limit=2 if prior else 1, timeout_s=0.2)
        assert f"recent frame types: {[prior] if prior else []}" in str(caught.value)
        ws.send_json({"type": "pong"})
        assert receive_until(ws, "pong") == {"type": "pong"}


def test_execution_reconciliation_is_correlated_and_scoped_to_requested_calls(server):
    runtime = server.APP.require_runtime()
    sid = runtime.sessions.create_session()
    runtime.session_runtimes.ensure_runtime(sid)
    repository = runtime.session_runtimes.repository
    token = dict(chat_id=sid,run_id='audit-run',call_id='cell-call',request_fingerprint='hash')
    repository.reserve_outer_tool_call(tool_name='ipython',**token)
    repository.finish_outer_tool_call(**token,state='succeeded',outcome={'status':'ok','source_result':'private result'})
    with TestClient(server.app).websocket_connect(f"/ws?token={server.AUTH_TOKEN}") as ws:
        ws.send_json({'type':'chat:execution:get','session_id':sid,'request_id':'read-1',
                      'run_id':'audit-run','admission_id':'observed-admission','call_ids':['cell-call','absent']})
        response = receive_until(ws,'chat:execution')
        assert response['request_id'] == 'read-1' and response['session_id'] == sid
        assert response['observed_admission_id'] == 'observed-admission'
        assert response['observed_run_id'] == 'audit-run' and response['busy'] is False
        assert [row['call_id'] for row in response['calls']] == ['cell-call']
        assert response['calls'][0]['status'] == 'ok'
        assert 'private result' not in str(response)
        ws.send_json({'type':'chat:execution:get','session_id':sid,'request_id':'read-2',
                      'run_id':'different-run','admission_id':'observed-admission','call_ids':['cell-call']})
        assert receive_until(ws,'chat:execution')['calls'] == []


def test_trace_annotation_ack_is_correlated_and_cannot_target_a_later_run(server, monkeypatch):
    sessions = server.APP.require_runtime().sessions
    sid = sessions.create_session()
    sessions.append_messages(sid, [
        {"role": "assistant", "text": "First reply", "run_id": "trace-first"},
        {"role": "assistant", "text": "Later reply", "run_id": "trace-later"},
    ])
    client = TestClient(server.app)
    with client.websocket_connect(f"/ws?token={server.AUTH_TOKEN}") as ws:
        command = {"type": "chat:session:annotate", "id": sid, "run_id": "trace-first",
                   "request_id": "trace-request", "steps": [{"label": "Stopped", "status": "cancelled"}]}
        with monkeypatch.context() as guard:
            def forbid_hydration(*args, **kwargs):
                raise AssertionError("An annotation acknowledgment hydrated conversation history")
            guard.setattr(sessions.repository, "history_nodes", forbid_hydration)
            for _ in range(2):
                ws.send_json(command)
                ack = receive_until(ws, "chat:session:annotated")
                assert ack == {"type": "chat:session:annotated", "ok": True, "id": sid,
                               "run_id": "trace-first", "request_id": "trace-request"}
        messages = sessions.get_session(sid)["messages"]
        assert messages[0]["steps"][0]["status"] == "cancelled"
        assert not messages[1].get("steps")
        ws.send_json({**command, "run_id": "missing-run", "request_id": "missing-request"})
        rejected = receive_until(ws, "chat:session:annotated")
        assert rejected["ok"] is False and rejected["request_id"] == "missing-request"


def test_chat_session_protocol_over_ws(server):
    client = TestClient(server.app)
    with client.websocket_connect(f"/ws?token={server.AUTH_TOKEN}") as ws:
        # The Main Deck owns hydration; the server pushes only shared state.
        sessions = _request_sessions(ws)
        assert "active_id" in sessions and "items" in sessions

        # New session: broadcast list (active flips) + a direct transcript reply.
        ws.send_json({"type": "chat:session:new", "request_id": "new-chat-test"})
        new_list = receive_until(ws, "chat:sessions")
        new_sess = receive_until(ws, "chat:session")
        new_id = new_sess["session"]["id"]
        assert new_list["active_id"] == new_id
        assert new_sess["session"]["messages"] == []
        assert new_sess["navigation"] == {"request_id": "new-chat-test", "requested_id": "",
                                          "effective_id": new_id, "status": "created"}

        ws.send_json({"type": "chat:session:new", "request_id": "new-chat-test"})
        replay_list = receive_until(ws, "chat:sessions")
        replay = receive_until(ws, "chat:session")
        assert replay["session"]["id"] == new_id
        assert len(replay_list["items"]) == len(new_list["items"])

        # Fetch by id.
        ws.send_json({"type": "chat:session:get", "id": new_id})
        got = receive_until(ws, "chat:session")
        assert got["session"]["id"] == new_id

        # Rename propagates to the broadcast list.
        ws.send_json({"type": "chat:session:rename", "id": new_id, "title": "Renamed session"})
        renamed = receive_until(ws, "chat:sessions")
        assert any(s["id"] == new_id and s["title"] == "Renamed session"
                   for s in renamed["items"])

        # Delete the active session: it disappears and active falls back.
        ws.send_json({"type": "chat:session:delete", "id": new_id})
        after_list = receive_until(ws, "chat:sessions")
        assert all(s["id"] != new_id for s in after_list["items"])
        assert after_list["active_id"] != new_id
        fallback = receive_until(ws, "chat:session")
        assert fallback["session"] is not None


@pytest.mark.parametrize("fault", ["none", "before_commit", "after_commit"])
def test_delete_result_is_correlated_and_follows_the_tombstone(server, monkeypatch, fault):
    runtime = server.APP.require_runtime()
    sessions = runtime.sessions
    runtimes = runtime.session_runtimes
    other = sessions.create_session("Surviving chat")
    sid = sessions.create_session("Chat to delete")
    observed_fault = []

    def fail_deletion():
        observed_fault.append(sessions.has_session(sid))
        raise OSError("private fixture detail")

    if fault == "before_commit":
        runtimes.register_chat_tombstone_cleanup(lambda _sid: fail_deletion())
    elif fault == "after_commit":
        update_continuation = runtimes.repository.update_continuation

        def fail_finalization(chat_id, state, *args, **kwargs):
            if chat_id == sid and state == "owner_tombstoned":
                fail_deletion()
            return update_continuation(chat_id, state, *args, **kwargs)

        monkeypatch.setattr(runtimes.repository, "update_continuation", fail_finalization)

    with TestClient(server.app).websocket_connect(f"/ws?token={server.AUTH_TOKEN}") as ws:
        operation = "chat:session:delete"
        ws.send_json({"type": operation, "id": sid, "request_id": "delete-request"})
        if fault == "before_commit":
            response = receive_until(ws, "chat:session:error")
            assert response == {
                "type": "chat:session:error", "operation": operation,
                "session_id": sid, "request_id": "delete-request",
                "error": "Could not delete that conversation",
            }
            assert observed_fault == [True]
            assert sessions.has_session(sid)
        else:
            event = {"type": "chat:session:deleted", "session_id": sid, "id": sid}
            assert receive_until(ws, event["type"]) == {**event, "request_id": "delete-request"}
            assert receive_until(ws, event["type"]) == event
            assert receive_until(ws, "chat:session")["session"]["id"] == other
            assert observed_fault == ([False] if fault == "after_commit" else [])
            assert not sessions.has_session(sid)

        ws.send_json({"type": operation, "id": "absent", "request_id": "absent-request"})
        assert receive_until(ws, "chat:session:error") == {
            "type": "chat:session:error", "operation": operation,
            "session_id": "absent", "request_id": "absent-request", "error": "unknown session",
        }


def test_chat_project_protocol_is_correlated_and_persistent(server, tmp_path):
    project_root = tmp_path / "project"
    project_root.mkdir()
    client = TestClient(server.app)
    with client.websocket_connect(f"/ws?token={server.AUTH_TOKEN}") as ws:
        _request_sessions(ws)
        session_id = server.APP.require_runtime().sessions.create_session()
        ws.send_json({
            "type": "chat:project:set",
            "chat_id": session_id,
            "root": str(project_root),
            "request_id": "project-set-1",
        })
        result = receive_until(ws, "chat:project:result")
        assert result == {
            "type": "chat:project:result",
            "chat_id": session_id,
            "request_id": "project-set-1",
            "ok": True,
            "project_revision": 1,
            "project": {
                "root": str(project_root.resolve()), "name": "project",
            },
        }
        assert server.APP.require_runtime().sessions.get_project(session_id) == result["project"]

        ws.send_json({
            "type": "chat:project:set",
            "chat_id": session_id,
            "root": "relative/path",
            "request_id": "project-set-2",
        })
        rejected = receive_until(ws, "chat:project:result")
        assert rejected["ok"] is False
        assert rejected["project"] is None
        assert rejected["error"]["code"] == "project_root_not_absolute"

        ws.send_json({
            "type": "chat:project:set",
            "chat_id": session_id,
            "root": None,
            "request_id": "project-clear-1",
        })
        cleared = receive_until(ws, "chat:project:result")
        assert cleared["ok"] is True and cleared["project"] is None
        assert cleared["project_revision"] == 2


@pytest.mark.asyncio
async def test_chat_project_commit_has_one_reply_when_broadcast_fails(server, tmp_path):
    import ws_chat_sessions

    handlers = {}

    def on(*names):
        def decorate(fn):
            for name in names:
                handlers[name] = fn
            return fn
        return decorate

    ws_chat_sessions.register(on)
    sessions = server.APP.require_runtime().sessions
    chat_id = sessions.create_session()
    project = tmp_path / "project"
    project.mkdir()
    websocket = SimpleNamespace(send_json=AsyncMock())
    runtime = SimpleNamespace(
        sessions=sessions,
        chat=SimpleNamespace(
            sessions_message=lambda: {"type": "chat:sessions"},
        ),
    )
    srv = SimpleNamespace(
        require_runtime=lambda: runtime,
        hub=SimpleNamespace(broadcast=AsyncMock(side_effect=RuntimeError("offline"))),
    )

    await handlers["chat:project:set"](
        srv, websocket, SimpleNamespace(),
        {
            "type": "chat:project:set", "chat_id": chat_id,
            "root": str(project), "request_id": "project-once",
        },
    )

    websocket.send_json.assert_awaited_once()
    reply = websocket.send_json.await_args.args[0]
    assert reply["ok"] is True and reply["request_id"] == "project-once"
    assert sessions.get_project(chat_id)["root"] == str(project.resolve())


def test_chat_search_protocol_over_ws(server):
    client = TestClient(server.app)
    with client.websocket_connect(f"/ws?token={server.AUTH_TOKEN}") as ws:
        _request_sessions(ws)

        # Seed a session with a distinctive exchange, then search for it.
        sessions = server.APP.require_runtime().sessions
        sid = sessions.create_session()
        sessions.append_messages(sid, [
            {"role": "user", "text": "please open the quokka spreadsheet"},
            {"role": "assistant", "text": "Opened the quokka spreadsheet."},
        ])

        ws.send_json({"type": "chat:search", "query": "quokka"})
        res = receive_until(ws, "chat:search:results")
        assert res["query"] == "quokka"
        assert res["items"], "seeded message must be found"
        assert res["items"][0]["session_id"] == sid
        assert "quokka" in res["items"][0]["snippet"].lower()

        ws.send_json({"type": "chat:search", "request_id": "new-search", "query": "quokka"})
        hit = receive_until(ws, "chat:search:results")
        assert hit["request_id"] == "new-search"
        match = next(item for item in hit["items"] if item["session_id"] == sid and item["kind"] == "message")
        for expected in ("outdated", None, match["branch_id"]):
            ws.send_json({"type": "chat:history:around", "session_id": sid, "request_id": "match",
                          "node_id": match["node_id"], "expected_branch_id": expected})
            window = receive_until(ws, "chat:history:window")
            if expected == match["branch_id"]:
                assert window["branch_id"] == expected and window["messages"]
            else:
                assert window["error"] == "history_node_unavailable" and window["messages"] == []

        # Blank query returns no hits (client clears back to the session list).
        ws.send_json({"type": "chat:search", "query": "   "})
        empty = receive_until(ws, "chat:search:results")
        assert empty["items"] == []


def test_chat_pin_archive_protocol_over_ws(server):
    client = TestClient(server.app)
    with client.websocket_connect(f"/ws?token={server.AUTH_TOKEN}") as ws:
        _request_sessions(ws)
        sessions = server.APP.require_runtime().sessions
        sid = sessions.create_session()
        sessions.append_messages(sid, [
            {"role": "user", "text": "pin me"},
            {"role": "assistant", "text": "ok"},
        ])

        ws.send_json({"type": "chat:session:pin", "id": sid, "value": True})
        pinned = receive_until(ws, "chat:sessions")
        row = next(s2 for s2 in pinned["items"] if s2["id"] == sid)
        assert row.get("pinned") is True
        assert pinned["items"][0]["id"] == sid, "pinned session sorts first"

        ws.send_json({"type": "chat:session:archive", "id": sid, "value": True})
        archived = receive_until(ws, "chat:sessions")
        row = next(s2 for s2 in archived["items"] if s2["id"] == sid)
        assert row.get("archived") is True

        ws.send_json({"type": "chat:session:pin", "id": sid, "value": False})
        unpinned = receive_until(ws, "chat:sessions")
        row = next(s2 for s2 in unpinned["items"] if s2["id"] == sid)
        assert not row.get("pinned")


@pytest.mark.asyncio
async def test_detached_same_chat_switch_hydrates_without_changing_global_default(
    tmp_path, monkeypatch,
):
    import ws_chat_sessions
    from tests.support.conversation_sessions import open_sessions

    handlers = {}

    def on(*names):
        def decorate(fn):
            for name in names:
                handlers[name] = fn
            return fn
        return decorate

    ws_chat_sessions.register(on)
    sessions = open_sessions(tmp_path / "chats")
    pinned = sessions.create_session("Pinned", make_active=True)
    main_default = sessions.create_session("Main", make_active=True)
    attach = Mock()
    runtime = SimpleNamespace(
        sessions=sessions,
        session_runtimes=SimpleNamespace(attach=attach),
    )
    srv = SimpleNamespace(
        require_runtime=lambda: runtime,
        hub=SimpleNamespace(broadcast=AsyncMock()),
    )
    session = SimpleNamespace(
        view_role="detached_chat",
        viewed_session_id=pinned,
        attachment_id="detached-attachment",
    )
    websocket = SimpleNamespace(send_json=AsyncMock())
    monkeypatch.setattr(
        ws_chat_sessions,
        "_session_payload",
        lambda _srv, sid: {"id": sid, "project": None},
    )

    await handlers["chat:session:switch"](
        srv, websocket, session,
        {"type": "chat:session:switch", "id": pinned, "request_id": "hydrate"},
    )

    assert sessions.get_active() == main_default
    attach.assert_called_once_with(
        pinned, "detached-attachment", session, websocket,
    )
    srv.hub.broadcast.assert_not_awaited()
    reply = websocket.send_json.await_args.args[0]
    assert reply["type"] == "chat:session"
    assert reply["session"]["id"] == pinned
    assert reply["navigation"]["effective_id"] == pinned

    websocket.send_json.reset_mock()
    await handlers["chat:session:switch"](
        srv, websocket, session,
        {"type": "chat:session:switch", "id": main_default, "request_id": "wrong"},
    )
    rejected = websocket.send_json.await_args.args[0]
    assert rejected["type"] == "chat:switch:result"
    assert rejected["status"] == "rejected"
    assert sessions.get_active() == main_default


def test_correlated_runtime_refresh_unlocks_only_after_turn_release(server, monkeypatch):
    from session_catalog.support import SupportMatrix

    app = server.APP
    installed = app.require_runtime()
    sessions, registry = installed.sessions, installed.session_runtimes
    sid = sessions.create_session()
    registry.ensure_runtime(sid)
    route = {"mode": "cloud", "provider": "opencode-go", "model": "kimi-k3.1-pro"}
    assert sessions.set_model_route(sid, route)
    console = {"console_profile": "fixture", "console_models": {route["model"]: "openai"}}
    matrix = SupportMatrix.from_config({"cloud": {"oauth": {route["provider"]: console}}})
    monkeypatch.setattr(app.router, "_support_matrix", matrix)
    with TestClient(server.app).websocket_connect(f"/ws?token={server.AUTH_TOKEN}") as ws:
        def refresh(request_id):
            ws.send_json({"type": "chat:runtime:get", "id": sid, "request_id": request_id})
            message = receive_until(ws, "chat:runtime")
            assert message["id"] == sid and message["request_id"] == request_id
            return message["runtime"]

        admission = registry.try_reserve_run(sid)
        assert admission
        try:
            before = refresh("tool-in-flight")
            assert before["busy"] and not before["mutation_toggle_available"]
        finally:
            registry.finish_run(admission, status="completed")
        idle = refresh("after-settled")
        assert not idle["busy"] and idle["mutation_toggle_available"], idle["mutation_toggle_reason"]
        assert not idle["mutation_enabled"]
        ws.send_json({
            "type": "chat:runtime:mutation:set", "id": sid, "enabled": True,
            "expected_revision": idle["mutation_authority_revision"], "request_id": "user-change",
        })
        done = receive_until(ws, "chat:runtime:mutation:set:done")
        assert done["request_id"] == "user-change" and done["effective_enabled"]
        successor = registry.try_reserve_run(sid)
        assert successor
        try:
            current = refresh("successor-active")
            assert current["busy"] and current["mutation_enabled"] and not current["mutation_toggle_available"]
        finally:
            registry.finish_run(successor, status="completed")
        ws.send_json({"type": "chat:runtime:get", "id": sid})
        assert "request_id" not in receive_until(ws, "chat:runtime")


def test_context_refresh_reports_latest_input_even_when_the_next_turn_is_smaller(server, monkeypatch):
    app = server.APP
    sessions = app.require_runtime().sessions
    sid = sessions.create_session()
    route = {"mode": "cloud", "provider": "opencode-go", "model": "kimi-k3.1-pro"}
    assert sessions.set_model_route(sid, route)
    history = []
    monkeypatch.setattr(app.router, "model_request_manifest_snapshot", lambda: {"items": list(history)})
    with TestClient(server.app).websocket_connect(f"/ws?token={server.AUTH_TOKEN}") as ws:
        for index, count in enumerate((62500, 4500), start=1):
            history.append({
                "manifest_id": f"call-{index}", "captured_at": float(index),
                "run": {"session_id": sid, "run_id": f"run-{index}"},
                "route": {**route, "selected_mode": route["mode"]},
                "budget": {"context_limit_tokens": 1048576},
                "usage": {"input_tokens": count, "measurement": "provider_reported"},
            })
            ws.send_json({"type": "chat:context", "id": sid, "request_id": f"refresh-{index}"})
            frame = receive_until(ws, "chat:context")
            assert frame["request_id"] == f"refresh-{index}" and frame["session_id"] == sid
            assert frame["manifest_id"] == f"call-{index}" and frame["used_tokens"] == count
            assert frame["measurement"] == "provider_reported"
        ws.send_json({"type": "chat:context", "id": sid})
        assert "request_id" not in receive_until(ws, "chat:context")


def test_mutation_authority_protocol_settles_and_rejects_with_request_id(server):
    client = TestClient(server.app)
    with client.websocket_connect(f"/ws?token={server.AUTH_TOKEN}") as ws:
        _request_sessions(ws)
        sid = server.APP.require_runtime().sessions.create_session()
        with patch.object(
            server.APP.require_runtime().catalog.mutation_authority,
            "set_mutation",
            return_value={
                "ok": True,
                "mutation_enabled": True,
                "authority_revision": 4,
            },
        ) as set_mutation:
            ws.send_json({
                "type": "chat:runtime:mutation:set",
                "id": sid,
                "enabled": True,
                "request_id": "mutation-request-1",
                "expected_revision": 0,
            })
            done = receive_until(ws, "chat:runtime:mutation:set:done")
            assert done["id"] == sid
            assert done["enabled"] is True
            assert done["request_id"] == "mutation-request-1"
            assert done["authority_revision"] == 4
            assert set_mutation.call_args.kwargs["expected_revision"] == 0

        with patch.object(
            server.APP.require_runtime().catalog.mutation_authority,
            "set_mutation",
            side_effect=RuntimeError(
                "mutation authority CAS failed (4 != 3)"
            ),
        ):
            ws.send_json({
                "type": "chat:runtime:mutation:set",
                "id": sid,
                "enabled": False,
                "request_id": "mutation-request-2",
                "expected_revision": 3,
            })
            rejected = receive_until(
                ws, "chat:runtime:mutation:set:rejected"
            )
            assert rejected["id"] == sid
            assert rejected["enabled"] is False
            assert rejected["request_id"] == "mutation-request-2"
            assert "authority CAS failed" in rejected["error"]
            snapshot = receive_until(ws, "chat:session")
            assert snapshot["session"]["id"] == sid

        ws.send_json({
            "type": "chat:runtime:mutation:set",
            "id": sid,
            "enabled": "false",
            "request_id": "mutation-request-3",
            "expected_revision": 0,
        })
        malformed = receive_until(
            ws, "chat:runtime:mutation:set:rejected"
        )
        assert malformed["request_id"] == "mutation-request-3"
        assert malformed["enabled"] is False
        assert "must be a boolean" in malformed["error"]

        ws.send_json({
            "type": "chat:runtime:mutation:set",
            "id": sid,
            "enabled": False,
            "request_id": "mutation-request-4",
        })
        missing_revision = receive_until(
            ws, "chat:runtime:mutation:set:rejected"
        )
        assert missing_revision["request_id"] == "mutation-request-4"
        assert "expected_revision" in missing_revision["error"]



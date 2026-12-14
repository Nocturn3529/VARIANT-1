from contextlib import nullcontext
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest

import ws_dispatch
from chat_session import ConnectionSession
from model_options import model_options
from model_runtime import engine_manager
from model_runtime.context import (
    LocalAttachmentUnavailable,
    model_route_configured,
    normalize_model_route,
    session_model_route,
    validate_worker_model_route,
)
from session_runtime import SessionRuntimeRegistry, SessionRuntimeRepository
from tests.support.conversation_sessions import open_sessions


ATTACHED = {
    "mode": "local", "provider": "local", "model": "team/model", "updated_at": 123.5,
    "reasoning_effort": "", "_local_attachment_v1": True,
}


def _seed(sessions, route):
    sid = sessions.create_session()

    def install(state):
        state["model_route"] = dict(route)
        return True

    assert sessions._change_state(sid, install)[0]
    return sid


@pytest.fixture
def profile(tmp_path):
    sid = _seed(open_sessions(tmp_path / "chats"), ATTACHED)
    sessions = open_sessions(tmp_path / "chats")
    registry = SessionRuntimeRegistry(SessionRuntimeRepository(str(tmp_path / "runtime.sqlite3")))
    router = SimpleNamespace(
        mode="cloud", cloud_provider="fixture", model_name="team/model",
        engine_ready=True, inference_runtime_id="settings-server", cfg={"local": {}},
        engine=SimpleNamespace(model="team/model", request_adapter="fixture"),
        _support_matrix=SimpleNamespace(validate=Mock()),
        list_provider_info=lambda: [{"name": "fixture", "model": "choice", "api_key_configured": True}],
        list_cloud_models=AsyncMock(return_value=[]),
        get_cloud_model=lambda _: "choice", has_cloud_key=lambda _: True,
        bind_model_route=Mock(side_effect=lambda route: nullcontext(route)),
        context_limit_tokens=lambda _: 8192,
    )
    runtime = SimpleNamespace(
        sessions=sessions, session_runtimes=registry, chat=SimpleNamespace(compress_messages=AsyncMock()),
        models=SimpleNamespace(scan_models=lambda: [], restart_engine=AsyncMock()),
    )
    return SimpleNamespace(router=router, require_runtime=lambda: runtime, sid=sid)


async def _select(host, **choice):
    socket = SimpleNamespace(send_json=AsyncMock())
    await ws_dispatch.HANDLERS["mode:set"](
        host, socket, ConnectionSession(viewed_session_id=host.sid),
        {"id": host.sid, "request_id": "choose", "scope": "session", **choice},
    )
    ack = socket.send_json.await_args.args[0]
    assert ack["type"] == "session:settings:ack"
    return ack


@pytest.mark.parametrize("marker", [True, False, None, 1, "false", {}])
def test_attachment_presence_blocks_same_name_and_default_inheritance(profile, marker):
    sessions = profile.require_runtime().sessions
    tagged = dict(ATTACHED, _local_attachment_v1=marker)
    sid = _seed(sessions, tagged)
    for incomplete in (tagged, {"mode": "local"}, {"mode": "cloud", "model": "choice"}):
        assert not sessions.set_model_route(sid, incomplete)
    for mode in ("local", "cloud"):
        profile.router.mode = mode
        with pytest.raises(LocalAttachmentUnavailable, match="model picker"):
            session_model_route(sessions, sid, profile.router, pin_default=True)
        with pytest.raises(LocalAttachmentUnavailable):
            normalize_model_route(profile.router, tagged)
        with pytest.raises(LocalAttachmentUnavailable):
            validate_worker_model_route(profile.router, tagged)
        assert model_route_configured(profile.router, tagged) is False
        assert sessions.get_session(sid)["model_route"] == tagged


@pytest.mark.asyncio
@pytest.mark.parametrize("text", ["hello", "/system-status"])
async def test_attachment_refusal_precedes_binding_and_warmup(server, monkeypatch, text):
    host = server.APP
    runtime = host.require_runtime()
    sid = _seed(runtime.sessions, ATTACHED)
    session = ConnectionSession(viewed_session_id=sid)
    socket = SimpleNamespace(send_json=AsyncMock())
    monkeypatch.setattr(host.router.engine, "model", ATTACHED["model"])
    monkeypatch.setattr(host.router, "push_model_route", Mock())
    monkeypatch.setattr(runtime.chat, "handle_chat", AsyncMock())
    monkeypatch.setattr(engine_manager, "ensure_local_engine", AsyncMock())
    await runtime.chat.run_task(socket, text, session, turn_seq=session.reserve_turn())
    host.router.push_model_route.assert_not_called()
    engine_manager.ensure_local_engine.assert_not_awaited()
    runtime.chat.handle_chat.assert_not_awaited()
    done = next(call.args[0] for call in socket.send_json.await_args_list if call.args[0]["type"] == "done")
    assert "model picker" in done["text"] and not runtime.session_runtimes.is_busy(sid)
    assert runtime.sessions.get_session(sid)["model_route"] == ATTACHED


@pytest.mark.asyncio
async def test_picker_is_passive_and_requires_a_fresh_session_choice(profile):
    runtime = profile.require_runtime()
    socket = SimpleNamespace(send_json=AsyncMock())
    await ws_dispatch.HANDLERS["session:settings:get"](
        profile, socket, ConnectionSession(viewed_session_id=profile.sid), {"id": profile.sid},
    )
    snapshot = socket.send_json.await_args.args[0]
    assert snapshot["route"] is None and "model picker" in snapshot["error"]
    for refresh in (False, True):
        options = await model_options(profile, profile.sid, refresh=refresh)
        assert "model picker" in options["current"]["unavailable_reason"]
        assert not options["current"]["model"]
        assert any(row["id"] == "fixture" for row in options["providers"])
    for choice in (
        {"mode": "local"}, {"mode": "cloud", "model": "choice"},
        {"mode": "cloud", "provider": "fixture"}, {"mode": "local", "model": "different"},
        {"mode": "local", "model": "team/model", "provider": "cloud"}, ATTACHED,
    ):
        ack = await _select(profile, **choice)
        assert ack["status"] == "rejected" and ack["code"] == "model_selection_required"
        assert runtime.sessions.get_session(profile.sid)["model_route"] == ATTACHED
    profile.router.list_cloud_models.assert_not_awaited()
    profile.router.bind_model_route.assert_not_called()
    runtime.models.restart_engine.assert_not_awaited()
    runtime.chat.compress_messages.assert_not_awaited()


@pytest.mark.asyncio
async def test_failed_replacement_keeps_attachment_guard_and_explicit_retry_available(profile):
    runtime = profile.require_runtime()
    profile.router.inference_runtime_id = "llamacpp"
    choice = {"mode": "local", "model": "fresh.gguf"}
    runtime.models.scan_models = lambda: [{"path": choice["model"]}]
    runtime.models.restart_engine.return_value = "failed"
    assert (await _select(profile, **choice))["code"] == "local_model_switch_failed"
    with pytest.raises(LocalAttachmentUnavailable):
        session_model_route(runtime.sessions, profile.sid, profile.router)
    assert runtime.sessions.get_session(profile.sid)["model_route"] == ATTACHED
    profile.router.bind_model_route.assert_not_called()
    assert (await _select(profile, mode="cloud", provider="fixture", model="choice"))["status"] == "applied"


@pytest.mark.asyncio
@pytest.mark.parametrize("mode", ["cloud", "local", "gguf"])
async def test_explicit_replacement_binds_only_the_fresh_route_and_survives_reopen(profile, tmp_path, mode):
    runtime = profile.require_runtime()
    if mode == "cloud":
        choice = {"mode": "cloud", "provider": "fixture", "model": "choice"}
    else:
        choice = {"mode": "local", "provider": "local", "model": "team/model"}
        if mode == "gguf":
            profile.router.inference_runtime_id = "llamacpp"
            profile.router.engine.model = choice["model"] = str(tmp_path / "fresh.gguf")
            runtime.models.scan_models = lambda: [{"path": choice["model"]}]
    ack = await _select(profile, **choice)
    assert ack["status"] == "applied" and ack["route"] == choice
    profile.router.bind_model_route.assert_called_once_with(choice)
    runtime.models.restart_engine.assert_not_awaited()
    reopened = open_sessions(tmp_path / "chats")
    assert session_model_route(reopened, profile.sid, profile.router) == choice
    assert "_local_attachment_v1" not in reopened.get_session(profile.sid)["model_route"]

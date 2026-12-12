"""New-chat defaults are independent of the viewed chat and save as one choice."""

from copy import deepcopy
import json
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

import llm_router_config
import ws_config
import ws_dispatch
from chat_session import ConnectionSession
from llm_router import LLMRouter
from model_runtime.context import normalize_model_route
from tests.support.conversation_sessions import open_sessions
from tests.support.websocket import receive_until


CHOICE = {"mode": "cloud", "provider": "anthropic", "model": "claude-sonnet-4-6"}


@pytest.fixture
def host(tmp_path, monkeypatch):
    path = tmp_path / "llm_config.json"
    path.write_text(json.dumps({
        "mode": "local", "local": {"model": ""},
        "cloud": {
            "provider": "xai", "anthropic_model": "claude-previous",
            "xai_model": "unrelated", "keys": {"anthropic": "test-only"},
        },
    }), encoding="utf-8")
    router = LLMRouter(llm_router_config.load_llm_config(str(path)), str(tmp_path), str(path))
    tasks = []

    def record_task(coro, *, name):
        coro.close()
        tasks.append(name)

    monkeypatch.setattr(ws_config, "background_tasks", SimpleNamespace(spawn=record_task))
    runtime = SimpleNamespace(
        models=SimpleNamespace(config_status=lambda: {
            "type": "config", "mode": router.mode,
            "provider": router.cloud_provider, "cloud_model": router.get_cloud_model(),
        }),
        session_runtimes=None, kernel=None, session_control=None,
        chat=SimpleNamespace(sessions_message=lambda: {"type": "chat:sessions"}),
    )
    return SimpleNamespace(
        router=router, require_runtime=lambda: runtime, tasks=tasks, path=path,
        engine_status_message=lambda: {"type": "engine", "mode": router.mode},
        hub=SimpleNamespace(broadcast=AsyncMock()),
    )


class Socket:
    def __init__(self):
        self.messages = []

    async def send_json(self, message):
        self.messages.append(message)


async def select(host, socket, selection, session=None):
    await ws_dispatch.HANDLERS["mode:set"](host, socket, session or ConnectionSession(), {
        "type": "mode:set", "request_id": "choose-1", **selection,
    })


@pytest.mark.parametrize("scope", [{}, {"scope": "default"}])
async def test_exact_choice_saved_once_and_pinned_only_for_new_chats(host, tmp_path, monkeypatch, scope):
    sessions = host.require_runtime().sessions = open_sessions(tmp_path / "chats")
    old_id = sessions.create_session()
    original = {"mode": "local", "provider": "local", "model": "old.gguf"}
    assert sessions.set_model_route(old_id, original)
    session = ConnectionSession(viewed_session_id=old_id)
    writes = []
    replace = llm_router_config.os.replace

    def record_replace(source, target):
        if Path(target) == host.path:
            assert host.router.mode == "local"
            assert host.router.cloud_provider == "xai"
            writes.append(json.loads(Path(source).read_text(encoding="utf-8")))
        return replace(source, target)

    monkeypatch.setattr(llm_router_config.os, "replace", record_replace)
    socket = Socket()
    await select(host, socket, {**CHOICE, **scope, "provider": "Anthropic"}, session)
    assert len(writes) == 1
    assert writes[0]["cloud"]["anthropic_model"] == CHOICE["model"]
    assert writes[0]["cloud"]["xai_model"] == "unrelated"
    assert host.tasks == ["local-engine-route-change"]
    assert socket.messages == [
        {"type": "mode:ack", "request_id": "choose-1", "status": "applied", "route": CHOICE},
        {"type": "config", "mode": "cloud", "provider": "anthropic", "cloud_model": CHOICE["model"]},
    ]
    reloaded = LLMRouter(llm_router_config.load_llm_config(str(host.path)), str(tmp_path), str(host.path))
    assert normalize_model_route(reloaded) == normalize_model_route(host.router, CHOICE)
    assert session.viewed_session_id == old_id
    await ws_dispatch.HANDLERS["chat:session:new"](host, socket, session, {"request_id": "create-1"})
    assert session.viewed_session_id != old_id
    assert sessions.get_model_route(session.viewed_session_id) == normalize_model_route(host.router, CHOICE)
    assert sessions.get_model_route(old_id) == original


@pytest.mark.parametrize(("patch", "code"), [
    ({"scope": "typo"}, "invalid_scope"),
    ({"mode": "other"}, "invalid_mode"),
    ({"mode": "local"}, "invalid_local_selection"),
    ({"provider": " "}, "invalid_provider"),
    ({"provider": "missing"}, "unknown_provider"),
    ({"provider": ["anthropic"]}, "invalid_provider"),
    ({"model": None}, "invalid_model"),
    ({"model": "   "}, "invalid_model"),
    ({"model": "x" * 301}, "invalid_model"),
    ({"model": "claude-\ninvalid"}, "invalid_model"),
    ({"model": "wrong-family"}, "unsupported_model_route"),
    ({"provider": "ollama", "model": "local:latest"}, "invalid_model"),
    ({"provider": "hermes", "model": "missing:free"}, "model_unavailable"),
    ({"provider": "gemini", "model": "gemini-test"}, "provider_not_configured"),
])
async def test_invalid_selection_does_not_change_default(host, monkeypatch, patch, code):
    for name in host.router.provider_profile("gemini").env_vars:
        monkeypatch.delenv(name, raising=False)
    host.router._nous_models = {"available:free": {}}
    before = host.path.read_bytes(), deepcopy(host.router.cfg)
    socket = Socket()
    await select(host, socket, {**CHOICE, **patch})
    reply, = socket.messages
    assert (reply["type"], reply["request_id"], reply["status"]) == ("mode:ack", "choose-1", "rejected")
    assert reply["code"] == code and reply["error"]
    assert (host.path.read_bytes(), host.router.cfg) == before
    assert host.router.mode == "local" and not host.tasks
    host.hub.broadcast.assert_not_awaited()


async def test_failed_replace_cannot_leak_into_next_save(host, monkeypatch):
    before = host.path.read_bytes(), deepcopy(host.router.cfg), deepcopy(host.router._config_baseline)

    def fail(source, target):
        raise OSError("private path details")

    socket = Socket()
    with monkeypatch.context() as patch:
        patch.setattr(llm_router_config.os, "replace", fail)
        await select(host, socket, CHOICE)
    reply, = socket.messages
    assert reply["status"] == "rejected" and reply["request_id"] == "choose-1"
    assert reply["code"] == "default_model_save_failed" and "private" not in reply["error"]
    assert (host.path.read_bytes(), host.router.cfg, host.router._config_baseline) == before
    assert host.router.mode == "local" and not host.tasks
    host.router.set_local_prewarm(True)
    saved = llm_router_config.load_llm_config(str(host.path))
    assert saved["mode"] == "local" and saved["cloud"] == before[1]["cloud"]


async def test_reconfirming_exact_route_preserves_unrelated_external_edits(host):
    await select(host, Socket(), CHOICE)
    other = llm_router_config.load_llm_config(str(host.path))
    other["mode"] = "local"
    other["cloud"].update(provider="xai", anthropic_model="claude-elsewhere", xai_model="new-xai")
    llm_router_config.save_config(str(host.path), other, strict=True)
    await select(host, Socket(), CHOICE)
    saved = llm_router_config.load_llm_config(str(host.path))
    assert saved["mode"] == "cloud" and saved["cloud"]["provider"] == "anthropic"
    assert saved["cloud"]["anthropic_model"] == CHOICE["model"]
    assert saved["cloud"]["xai_model"] == "new-xai"


async def test_lost_ack_does_not_roll_back_default_or_skip_reconciliation(host):
    socket = SimpleNamespace(send_json=AsyncMock(side_effect=ConnectionError("closed")))
    with pytest.raises(ConnectionError, match="closed"):
        await select(host, socket, CHOICE)
    assert socket.send_json.await_count == 1
    assert host.tasks == ["local-engine-route-change"]
    assert normalize_model_route(host.router)["model"] == CHOICE["model"]
    assert llm_router_config.load_llm_config(str(host.path))["cloud"]["anthropic_model"] == CHOICE["model"]


async def test_legacy_mode_only_and_provider_only_keep_their_replies(host):
    socket = Socket()
    await select(host, socket, {"mode": "cloud", "provider": "anthropic", "request_id": ""})
    assert socket.messages == [{
        "type": "config", "mode": "cloud", "provider": "anthropic", "cloud_model": "claude-previous",
    }]
    await select(host, socket, {"mode": "local", "request_id": ""})
    assert socket.messages[-1]["type"] == "config" and host.router.mode == "local"
    await select(host, socket, {"mode": "other", "request_id": ""})
    assert socket.messages[-1]["type"] == "error"


async def test_switch_back_to_local_does_not_replace_either_saved_model(host):
    await select(host, Socket(), CHOICE)
    previous = deepcopy(host.router.cfg)
    socket = Socket()
    await select(host, socket, {"scope": "default", "mode": "local", "provider": "local"})
    ack, config = socket.messages
    assert ack["status"] == "applied" and ack["route"]["mode"] == "local"
    assert config["mode"] == "local"
    assert llm_router_config.load_llm_config(str(host.path)) == {**previous, "mode": "local"}


def test_websocket_setup_confirms_the_default_separately_from_the_open_chat(server, monkeypatch):
    from fastapi.testclient import TestClient

    router = server.APP.router
    monkeypatch.setenv("ANTHROPIC_API_KEY", "test-only")
    router.refresh_support_matrix()
    sessions = server.APP.require_runtime().sessions
    with TestClient(server.app).websocket_connect(f"/ws?token={server.AUTH_TOKEN}") as ws:
        ws.send_json({"type": "chat:session:new", "request_id": "start"})
        sid = receive_until(ws, "chat:session")["navigation"]["effective_id"]
        original = sessions.get_model_route(sid)
        ws.send_json({"type": "mode:set", "scope": "default", **CHOICE, "request_id": "default-1"})
        reply = receive_until(ws, "mode:ack", forbidden=("session:settings:ack",))
        assert reply == {"type": "mode:ack", "status": "applied", "request_id": "default-1", "route": CHOICE}
        config = receive_until(ws, "config")
        assert (config["mode"], config["provider"], config["cloud_model"]) == (
            "cloud", CHOICE["provider"], CHOICE["model"],
        )
        assert sessions.get_model_route(sid) == original
        ws.send_json({"type": "mode:set", "scope": "session", "id": sid, **CHOICE, "request_id": "chat-1"})
        chat = receive_until(ws, "session:settings:ack", forbidden=("mode:ack",))
        assert chat["status"] == "applied" and chat["request_id"] == "chat-1"
        assert sessions.get_model_route(sid)["model"] == CHOICE["model"]
        ws.send_json({"type": "mode:set", **CHOICE, "model": "", "request_id": "bad"})
        error = receive_until(ws, "mode:ack")
        assert error["status"] == "rejected" and error["request_id"] == "bad"
    with TestClient(server.app).websocket_connect(f"/ws?token={server.AUTH_TOKEN}") as ws:
        ws.send_json({"type": "config:get"})
        assert receive_until(ws, "config")["cloud_model"] == CHOICE["model"]

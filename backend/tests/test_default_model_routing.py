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
    pinned = sessions.get_model_route(session.viewed_session_id)
    assert pinned == CHOICE
    assert normalize_model_route(host.router, pinned) == normalize_model_route(host.router, CHOICE)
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


async def test_default_selection_checks_the_exact_reviewed_local_model_before_writing(host, tmp_path):
    await select(host, Socket(), CHOICE)
    saved = host.path.read_bytes()
    host.tasks.clear()
    file = tmp_path / "changed model Ω.gguf"
    file.touch()
    binary = tmp_path / "llama-server"
    binary.touch()
    host.router.engine.model = str(file)
    host.router.engine.binary = str(binary)
    for invalid in [None, "", True, {}, [], str(file) + " ", file.name, str(tmp_path / "previous.gguf")]:
        socket = Socket()
        await select(host, socket, {"mode": "local", "scope": "default", "expected_local_model": invalid})
        reply, = socket.messages
        assert reply["status"] == "rejected" and reply["code"] == "local_model_changed"
        assert host.path.read_bytes() == saved and host.router.mode == "cloud" and not host.tasks
    socket = Socket()
    await select(host, socket, {"mode": "local", "scope": "default", "expected_local_model": str(file)})
    reply, _ = socket.messages
    assert reply["status"] == "applied" and reply["route"]["model"] == str(file)
    assert host.router.mode == "local"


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

    async def catalog(provider, *, start_if_needed):
        return [CHOICE["model"]] if provider == CHOICE["provider"] and not start_if_needed else []

    router = server.APP.router
    monkeypatch.setattr(router, "list_cloud_models", catalog)
    monkeypatch.setenv("ANTHROPIC_API_KEY", "test-only")
    router.refresh_support_matrix()
    sessions = server.APP.require_runtime().sessions
    with TestClient(server.app).websocket_connect(f"/ws?token={server.AUTH_TOKEN}") as ws:
        ws.send_json({"type": "chat:session:new", "request_id": "start"})
        sid = receive_until(ws, "chat:session")["navigation"]["effective_id"]
        original = sessions.get_model_route(sid)
        ws.send_json({"type": "model:options", "id": sid, "request_id": "options"})
        options = receive_until(ws, "model:options")
        assert options["local_default_guard"] is True
        assert (options["session_id"], options["request_id"]) == (sid, "options")
        provider, = [row for row in options["providers"] if row["id"] == CHOICE["provider"]]
        assert provider["discovery"] == "live"
        assert CHOICE["model"] in {model["id"] for model in provider["models"]}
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


def _link_go(router, *models):
    profile = "a" * 32
    router.opencode_console.directory(profile).mkdir(parents=True, exist_ok=True)
    router.set_opencode_connection(profile, [{"id": model} for model in models])


def test_first_and_requested_chat_use_connected_workspace_without_changing_default(server, monkeypatch):
    from fastapi.testclient import TestClient

    router = server.APP.router
    sessions = server.APP.require_runtime().sessions
    assert router.mode == "local" and not router.engine_ready
    _link_go(router, "iceman-contributor-free", "kimi-k3.1-pro")
    before = deepcopy(router.cfg)
    stream = AsyncMock(side_effect=AssertionError("Creating a chat must not invoke the model"))
    monkeypatch.setattr(router, "stream", stream)
    expected = {"mode": "cloud", "provider": "opencode-go", "model": "kimi-k3.1-pro",
                "reasoning_effort": "max"}
    with TestClient(server.app).websocket_connect(f"/ws?token={server.AUTH_TOKEN}") as ws:
        first = sessions.get_active()
        assert sessions.get_model_route(first) == expected
        create = {"type": "chat:session:new", "request_id": "new-go"}
        ws.send_json(create)
        sid = receive_until(ws, "chat:session")["navigation"]["effective_id"]
        assert sid != first and sessions.get_model_route(sid) == expected
        ws.send_json({"type": "mode:set", "scope": "session", "id": sid, **expected,
                      "reasoning_effort": "medium", "request_id": "unsupported"})
        assert receive_until(ws, "session:settings:ack")["status"] == "rejected"
        assert sessions.get_model_route(sid) == expected
        chosen = {**expected, "reasoning_effort": "low"}
        assert sessions.set_model_route(sid, chosen)
        ws.send_json(create)
        assert receive_until(ws, "chat:session")["navigation"]["effective_id"] == sid
        assert sessions.get_model_route(sid) == chosen
    assert router.cfg == before
    stream.assert_not_called()


async def test_picker_distinguishes_fallback_existing_local_and_staged_gguf(host, tmp_path, monkeypatch):
    from model_options import model_options
    from model_runtime.context import session_model_route
    from model_runtime.new_chat import new_chat_default

    router = host.router
    runtime = host.require_runtime()
    sessions = runtime.sessions = open_sessions(tmp_path / "sessions")
    sid = sessions.create_session()
    router.cfg["cloud"]["provider"] = "opencode-go"
    _link_go(router, "iceman-contributor-free", "kimi-k3.1-pro", "gpt-6-luna")
    monkeypatch.setattr(router, "list_cloud_models", AsyncMock(return_value=["gpt-6-luna", "kimi-k3.1-pro"]))
    gguf, binary = tmp_path / "local.gguf", tmp_path / "llama-server"
    from session_catalog.profiles import ACTION_SURFACE
    runtime.models.scan_models = lambda: [{"path": str(gguf)}]
    runtime.session_runtimes = SimpleNamespace(ensure_runtime=lambda sid: SimpleNamespace(
        identity=SimpleNamespace(action_surface=ACTION_SURFACE)))
    router.engine.model, router.engine.binary = str(gguf), str(binary)
    gguf.touch()
    snapshot = await model_options(host, sid)
    assert snapshot["current"]["mode"] == "local" and not sessions.get_model_route(sid)
    assert snapshot["default_source"] == "fallback" and snapshot["local_model"] == ""
    assert snapshot["default"]["model"] == "gpt-6-luna"
    go = next(provider for provider in snapshot["providers"] if provider["id"] == "opencode-go")
    kimi = next(row for row in go["models"] if row["id"] == "kimi-k3.1-pro")
    assert kimi["reasoning_efforts"] == ["low", "high", "max"] and kimi["default_reasoning_effort"] == "max"
    assert session_model_route(sessions, sid, router, pin_default=True)["mode"] == "local"
    assert sessions.get_model_route(sid)["mode"] == "local"
    binary.touch()
    assert new_chat_default(router) == ({"mode": "local", "provider": "local", "model": str(gguf)}, "configured")
    router.mode = "cloud"
    snapshot = await model_options(host, sid)
    assert snapshot["default_source"] == "configured" and snapshot["default"]["mode"] == "cloud"
    assert snapshot["local_model"] == str(gguf)
    assert snapshot["current"]["mode"] == "local"


def test_go_fallback_honors_revocation_and_current_adapter_on_an_old_connection(host):
    from model_runtime.new_chat import new_chat_default
    from session_catalog.profiles import ACTION_SURFACE

    router = host.router
    router.cfg["cloud"]["provider"] = "opencode-go"
    _link_go(router, "gpt-6-luna", "qwen4-max")
    router.cfg["cloud"]["oauth"]["opencode-go"]["console_models"]["qwen4-max"] = "openai"
    router.cfg["action_surface"] = {"support_matrix": [
        {"profile": ACTION_SURFACE, "provider": "opencode-go", "model": "gpt-6-luna",
         "adapter": "openai.*", "status": "revoked"},
    ]}
    router.refresh_support_matrix()
    assert new_chat_default(router)[0]["model"] == "qwen4-max"
    router.cfg["cloud"]["opencode-go_model"] = "not-in-this-workspace"
    assert new_chat_default(router)[0]["model"] == "qwen4-max"


def test_disconnected_or_disabled_accounts_and_keyless_endpoints_are_not_defaults(host, monkeypatch):
    from model_runtime.new_chat import new_chat_default

    router = host.router
    for provider in router.provider_registry.list():
        for name in provider.env_vars:
            monkeypatch.delenv(name, raising=False)
    cloud = router.cfg["cloud"]
    cloud.update(provider="anthropic", keys={}, anthropic_model="claude-sonnet-4-6",
                 credential_pools={"anthropic": [{"id": "key", "enabled": False, "secret": "fixture"}]},
                 pool_strategies={"anthropic": "round_robin"})
    _link_go(router, "kimi-k3.1-pro")
    router.opencode_console.directory("a" * 32).rmdir()
    router.refresh_support_matrix()
    before = deepcopy(router.cfg)
    assert new_chat_default(router) == (normalize_model_route(router, mode="local"), "configured")
    assert router.cfg == before
    cloud["credential_pools"]["anthropic"][0]["enabled"] = True
    router.refresh_support_matrix()
    before = deepcopy(router.cfg)
    monkeypatch.setattr(router, "_credential_leases", lambda *args: pytest.fail("unexpected key rotation"))
    assert new_chat_default(router) == (normalize_model_route(router, CHOICE), "fallback")
    assert router.cfg == before

import asyncio
import json
from pathlib import Path
import sys

import httpx
import pytest

import background_tasks
from llm_router import LLMRouter
from model_runtime import opencode_console as console
from session_catalog.profiles import ACTION_SURFACE
from session_catalog.service import IPYTHON_PROVIDER_SPEC
from test_ws_oauth_lifecycle import Server, Socket, handlers
from tool_calling import ToolCallAccumulator


@pytest.fixture
def router(tmp_path, monkeypatch):
    config = tmp_path / "config.json"
    config.write_text('{"cloud":{}}')
    host = LLMRouter({"cloud": {}}, str(tmp_path), config_path=str(config), data_dir=str(tmp_path))
    helper = host.opencode_console
    helper.script.parent.mkdir(parents=True)
    helper.script.write_text('''
import json, os, sys
from pathlib import Path
state = Path(os.environ["XDG_DATA_HOME"]) / "signed-in"
assert os.environ["OPENCODE_CONSOLE_HARNESS"] == "VARIANT-1"
assert "OPENCODE_API_KEY" not in os.environ
command = sys.argv[1]
if command == "login":
    print("Open https://opencode.ai/console/device and confirm the code ABCD-1234", file=sys.stderr, flush=True)
    state.parent.mkdir(parents=True, exist_ok=True)
    state.write_text("approved")
elif command == "token":
    assert state.is_file() and sys.argv[2] == "--json"
    print(json.dumps({"access_token": "fixture-oauth", "expires_in": 3600}))
elif command == "logout":
    state.unlink(missing_ok=True)
''')
    monkeypatch.setenv("VARIANT1_NODE_EXECUTABLE", sys.executable)
    monkeypatch.setenv("OPENCODE_API_KEY", "unrelated-zen-key")
    monkeypatch.setenv("OPENCODE_GO_API_KEY", "saved-go-key")
    return host


def catalog(monkeypatch, document):
    original = httpx.AsyncClient
    def respond(request):
        assert str(request.url) == "https://opencode.ai/console/api/v1/models"
        assert request.headers["authorization"] == "Bearer fixture-oauth"
        return httpx.Response(200, json=document)
    monkeypatch.setattr(console.httpx, "AsyncClient",
                        lambda **kw: original(transport=httpx.MockTransport(respond), **kw))


@pytest.mark.asyncio
async def test_console_go_full_account_lifecycle(router, monkeypatch):
    catalog(monkeypatch, {
        "opencode": {"models": {"pay-as-you-go": {}}},
        "opencode-go": {"models": {"deepseek-v4.1-flash": {"limit": {"context": 100000}},
                                  "vector": {"type": "embedding"},
                                  "no-tools": {"capabilities": {"tools": {"supported": False}}}}},
    })
    monkeypatch.setattr(background_tasks, "spawn", lambda coro, **_: asyncio.create_task(coro))
    srv, socket = Server(), Socket()
    srv.router = router
    events = handlers()
    request = {"provider": "opencode-go", "request_id": "go-test", "open_browser": False}
    await events["cloud:oauth:start"](srv, socket, None, request)
    await srv._oauth_attempts["opencode-go"]["task"]
    pending, complete = socket.sent
    assert pending["type"] == "cloud:oauth:pending" and pending["user_code"] == "ABCD-1234"
    assert complete["type"] == "cloud:oauth:complete" and complete["status"]["connected"]
    assert "fixture-oauth" not in json.dumps([router.cfg, socket.sent])
    assert await router.list_cloud_models("opencode-go") == ["deepseek-v4.1-flash"]
    assert router._model_context_windows["opencode-go"] == {"deepseek-v4.1-flash": 100000}
    coordinates = dict(profile=ACTION_SURFACE, provider="opencode-go", adapter="openai.*")
    assert router._support_matrix.qualification(model="deepseek-v4.1-flash", **coordinates).status == "developer"
    assert router._support_matrix.qualification(model="pay-as-you-go", **coordinates) is None
    router.cfg["action_surface"] = {"support_matrix": [{**coordinates, "model": "deepseek-v4.1-flash", "status": "revoked"}]}
    router.refresh_support_matrix()
    assert router._support_matrix.qualification(model="deepseek-v4.1-flash", **coordinates).status == "revoked"
    router.cfg.pop("action_surface")
    profile = router._oauth_rec("opencode-go")["console_profile"]
    router.invalidate_oauth_access_token("opencode-go")
    assert not router._credential_leases("opencode-go")
    assert await router.ensure_oauth_fresh("opencode-go")
    assert [lease.secret for lease in router._credential_leases("opencode-go")] == ["fixture-oauth"]
    assert "fixture-oauth" in dict(router._known_model_secrets()).values()
    await events["cloud:oauth:disconnect"](srv, socket, None, request)
    assert socket.sent[-1]["type"] == "cloud:oauth:disconnected"
    assert not router.opencode_console.directory(profile).exists()
    assert not router.has_oauth("opencode-go")
    assert router._support_matrix.qualification(model="deepseek-v4.1-flash", **coordinates) is None
    assert [lease.secret for lease in router._credential_leases("opencode-go")] == ["saved-go-key"]


@pytest.mark.asyncio
async def test_console_no_go_workspace_preserves_active_connection(router, monkeypatch):
    catalog(monkeypatch, {"opencode": {"models": {"claude": {}}}})
    initial = "a" * 32
    router.opencode_console.directory(initial).mkdir(parents=True)
    router.set_oauth_tokens("opencode-go", console_profile=initial, auth_flow="console_cli", managed_external=True)
    with pytest.raises(console.ConsoleError, match="workspace has no Go"):
        async with router.opencode_console.sign_in(lambda *_: asyncio.sleep(0)):
            pytest.fail("An unavailable Go subscription was accepted")
    assert list(router.opencode_console.root.iterdir()) == [router.opencode_console.directory(initial)]
    assert router.has_oauth("opencode-go")


@pytest.mark.asyncio
@pytest.mark.parametrize(("model", "effort"), [("deepseek-v4.1-flash", "low"), ("kimi-k3.1-pro", "high")])
async def test_linked_go_chat_uses_workspace_route_after_restart(router, monkeypatch, model, effort):
    profile = "a" * 32
    directory = router.opencode_console.directory(profile) / "data"
    directory.mkdir(parents=True)
    (directory / "signed-in").write_text("approved")
    router.set_opencode_connection(profile, [{"id": model}])
    saved = json.loads(Path(router.config_path).read_text())
    restarted = LLMRouter(saved, router.app_root, config_path=router.config_path)
    requests = []
    original = httpx.AsyncClient
    def inference(request):
        assert str(request.url) == "https://opencode.ai/inference/go/openai/v1/chat/completions"
        assert request.headers["authorization"] == "Bearer fixture-oauth"
        assert request.headers["x-opencode-session"]
        payload = json.loads(request.content)
        assert payload["model"] == model and payload["tools"][0]["function"]["name"] == "ipython"
        assert payload["reasoning_effort"] == effort
        requests.append(request.url)
        tool_call = {"index": 0, "id": "go-1", "function": {"name": "ipython", "arguments": '{"code":"print(7)"}'}}
        event = {"choices": [{"delta": {"tool_calls": [tool_call]}, "finish_reason": "tool_calls"}]}
        return httpx.Response(200, headers={"Content-Type": "text/event-stream"},
                              text=f"data: {json.dumps(event)}\n\ndata: [DONE]\n\n")
    monkeypatch.setattr(console.httpx, "AsyncClient", lambda **kw: original(transport=httpx.MockTransport(inference), **kw))
    sink = ToolCallAccumulator()
    route = {"mode": "cloud", "provider": "opencode-go", "model": model, "reasoning_effort": effort}
    with restarted.bind_model_route(route, allow_recovery=False):
        async for _ in restarted.stream([{"role": "user", "content": "Print 7."}], route="cloud",
                                         tools=[IPYTHON_PROVIDER_SPEC], tool_call_sink=sink, prompt_cache_key="go-test-chat"):
            pass
    assert len(requests) == 1 and sink.actions()[0]["args"] == {"code": "print(7)"}


@pytest.mark.asyncio
async def test_cancelling_console_login_stops_cli_before_commit(router):
    helper = router.opencode_console
    helper.script.write_text('''
import sys, time
if sys.argv[1] == "login":
    print("Open https://opencode.ai/console/device and confirm the code ABCD-1234", file=sys.stderr, flush=True)
    time.sleep(60)
''')
    pending = asyncio.Event()
    async def verify(*_):
        pending.set()
    async def login():
        async with helper.sign_in(verify):
            pytest.fail("Cancelled sign-in completed")
    task = asyncio.create_task(login())
    await asyncio.wait_for(pending.wait(), 5)
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await asyncio.wait_for(task, 5)
    assert not list(helper.root.iterdir())


@pytest.mark.asyncio
async def test_console_rejects_external_verification_url(router):
    helper = router.opencode_console
    helper.script.write_text('import sys\nif sys.argv[1] == "login": print("Open https://example.com/ and confirm the code TEST", file=sys.stderr)')
    with pytest.raises(console.ConsoleError, match="unexpected sign-in address"):
        async with helper.sign_in(lambda *_: pytest.fail("Opened an unexpected address")):
            pytest.fail("Unexpected provider signed in")


@pytest.mark.asyncio
async def test_workspace_controls_are_bounded_persisted_and_replaced(router, monkeypatch):
    capabilities = {"reasoning": {
        "supported": True, "effort": ["max", "high", "bad", "max", {"bad": True}],
        "default": {"type": "effort", "value": "high"}, "effort_field": "arbitrary.path",
    }}
    catalog(monkeypatch, {"opencode-go": {"models": {
        "future-model": {"capabilities": capabilities},
        "kimi-k3.1-pro": {"capabilities": {"reasoning": {"supported": False}}},
    }}})
    rows = await console.workspace_models("fixture-oauth")
    router.set_opencode_connection("a" * 32, rows)
    saved = json.loads(Path(router.config_path).read_text())
    assert "arbitrary.path" not in json.dumps(saved)
    restarted = LLMRouter(saved, router.app_root, config_path=router.config_path)
    assert restarted.model_reasoning_options("opencode-go", "future-model") == {
        "reasoning_supported": True, "reasoning_efforts": ["high", "max"], "default_reasoning_effort": "high",
    }
    assert restarted.model_reasoning_options("opencode-go", "kimi-k3.1-pro") == {
        "reasoning_supported": False, "reasoning_efforts": [],
    }
    restarted.set_opencode_connection("a" * 32, [{"id": "future-model"}])
    assert not restarted.reasoning_efforts("opencode-go", "future-model")

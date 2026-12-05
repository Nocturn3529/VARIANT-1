import json
from types import SimpleNamespace

import pytest

from session_catalog.service import IPYTHON_PROVIDER_SPEC
from model_runtime.llama_server import LocalEngineError
from model_runtime import capabilities
from model_runtime.request_policy import (
    effective_reasoning_budget,
    resolve_cloud_request_policy,
)
from llm_router import LLMRouter
from llm_stream_diagnostics import StreamDiagnostics
from model_providers import CredentialLease, ProviderRegistry, ProviderRequestError
from model_providers import credentials as credential_module
from tool_calling import ToolCallAccumulator
from tests.support.model_config import with_test_support


def _router(cfg=None):
    return LLMRouter(
        with_test_support(
            cfg or {"mode": "cloud", "cloud": {"provider": "openai"}}
        ),
        ".",
    )


def test_local_capability_snapshot_uses_running_engine_facts_without_probe(tmp_path):
    projector = tmp_path / "vision.mmproj"
    projector.write_bytes(b"projector")
    router = SimpleNamespace(
        mode="local",
        engine=SimpleNamespace(
            mmproj=str(projector),
            supports_reasoning=False,
            ctx_size=32768,
            model="local.gguf",
        ),
    )

    assert capabilities.resolve(router).to_dict() == {
        "vision": True,
        "tools": True,
        "thinking": False,
        "ctx_size": 32768,
        "source": "local",
        "model": "local.gguf",
    }


def test_cloud_capability_snapshot_uses_provider_profile_without_probe():
    profile = SimpleNamespace(supports_vision=True, supports_reasoning=True)
    router = SimpleNamespace(
        mode="cloud",
        cloud_provider="xai",
        get_cloud_model=lambda: "grok-4.6",
        provider_profile=lambda provider: profile if provider == "xai" else None,
        context_limit_tokens=lambda route: (
            131072 if route == {
                "mode": "cloud", "provider": "xai", "model": "grok-4.6",
            } else 0
        ),
    )

    assert capabilities.resolve(router).to_dict() == {
        "vision": True,
        "tools": True,
        "thinking": True,
        "ctx_size": 131072,
        "source": "cloud",
        "model": "grok-4.6",
    }


def test_bundled_registry_has_hermes_aligned_profiles_and_aliases():
    registry = ProviderRegistry()
    assert len(registry.list()) == 47
    assert all(registry.get(name) is None for name in ('google-ai', 'antigravity', 'google-antigravity'))
    google = registry.get('gemini-oauth')
    assert google.api_style == 'gemini' and google.base_url == 'https://generativelanguage.googleapis.com/v1beta'
    assert google.auth_style == 'bearer' and not google.env_vars
    assert registry.canonical_name("claude") == "anthropic"
    assert registry.canonical_name("grok") == "xai"
    assert registry.get("lm-studio").name == "lmstudio"
    assert registry.get("codex-oauth").name == "openai-codex"
    assert registry.get("fireworks").base_url.endswith("/inference/v1")
    assert registry.get("upstage").default_model == "solar-pro4"
    assert registry.get("minimax-oauth").api_style == "anthropic"
    assert registry.get("minimax-oauth-cn").base_url.startswith("https://api.minimaxi.com/")
    hermes = registry.get("hermes")
    assert hermes.reasoning_effort_field == "reasoning_effort"
    assert hermes.reasoning_efforts == ()  # Each exact Nous model advertises its own scale.


def test_opencode_zen_and_go_require_keys_and_explicit_model_selection():
    registry = ProviderRegistry()
    profile = registry.get("opencode")

    assert profile.name == "opencode-zen"
    assert profile.auth_style == "bearer"
    assert profile.base_url == "https://opencode.ai/zen/v1"
    assert profile.models_url == "https://opencode.ai/zen/v1/models"
    assert profile.default_model == ""
    assert "OPENCODE_API_KEY" in profile.env_vars
    assert profile.supports_reasoning is True
    assert all(not model.startswith("opencode/") for model in profile.fallback_models)
    assert registry.get("opencode-free") is None
    assert profile.default_headers["User-Agent"] == "VARIANT-1"
    assert profile.prompt_cache_header == "x-opencode-session"


def test_optional_key_is_sent_when_configured_and_absent_when_keyless():
    registry = ProviderRegistry()
    zen = registry.get("opencode-zen").with_overrides({"auth_style":"optional"})
    assert LLMRouter._provider_headers(zen,"dummy-test-key")["Authorization"] == "Bearer dummy-test-key"
    assert "Authorization" not in LLMRouter._provider_headers(zen,"")
    local = registry.get("lmstudio")
    assert "Authorization" not in LLMRouter._provider_headers(local,"")


def test_provider_profiles_project_model_compatible_sampling_and_token_fields():
    registry = ProviderRegistry()
    openai = registry.get("openai")
    gpt5 = resolve_cloud_request_policy(
        openai, "gpt-5.6", {"temperature": 0.2, "top_p": 0.8},
    )
    gpt4 = resolve_cloud_request_policy(
        openai, "gpt-4o", {"temperature": 0.2, "top_p": 0.8},
    )
    claude = resolve_cloud_request_policy(
        registry.get("anthropic"),
        "claude-opus-4-7",
        {"temperature": 0.2, "top_p": 0.8},
    )

    assert gpt5.completion_token_field == "max_completion_tokens"
    assert gpt5.sampling == {}
    assert gpt4.completion_token_field == "max_tokens"
    assert gpt4.sampling == {"temperature": 0.2, "top_p": 0.8}
    assert claude.sampling == {}
    assert claude.structured_output_style == "anthropic_json_schema"


def test_reasoning_budget_is_separate_from_visible_output_allowance():
    router = SimpleNamespace(reasoning=True)
    sampling = {"max_tokens": 16_000, "reasoning_max_tokens": 1_024}

    assert effective_reasoning_budget(router, sampling, None) == 1_024
    assert effective_reasoning_budget(router, sampling, 256) == 256


def test_opencode_zen_has_no_implicit_anonymous_or_desktop_credential():
    router = _router({"mode": "cloud", "cloud": {"provider": "opencode-zen"}})

    assert router.has_cloud_key("opencode-zen") is False
    leases = router._credential_leases("opencode-zen")
    assert leases == []
    assert router.get_cloud_model("opencode-zen") == ""
    assert "Authorization" not in router._provider_headers(
        router.provider_profile("opencode-zen"), "",
    )


@pytest.mark.parametrize("provider,model,api,transport",[
    ("opencode-zen","gpt-6.1-sol","openai","responses"),
    ("opencode-go","grok-4.7","openai","responses"),
    ("opencode-zen","claude-sonnet-4-6","anthropic",""),
    ("opencode-zen","gemini-3.8-flash","gemini",""),
    ("opencode-zen","qwen3.8-max","openai",""),
    ("opencode-go","qwen3.8-max","anthropic",""),
    ("opencode-zen","minimax-m2.7","openai",""),
    ("opencode-go","minimax-m2.7","anthropic",""),
    ("opencode-go","space-bunny-free","openai",""),
])
def test_opencode_declared_model_wire_routes(provider,model,api,transport):
    profile = ProviderRegistry().get(provider).for_model(model)
    assert (profile.api_style,profile.wire_transport) == (api,transport)
    assert profile.name == provider


def test_declarative_plugin_can_override_a_profile(tmp_path):
    plugin = tmp_path / "openai-override"
    plugin.mkdir()
    (plugin / "provider.json").write_text(json.dumps({
        "name": "openai", "display_name": "Private OpenAI",
        "base_url": "https://models.example.test/v1",
    }), encoding="utf-8")
    registry = ProviderRegistry(plugin_dirs=[tmp_path])
    assert registry.get("openai").display_name == "Private OpenAI"
    assert registry.get("openai").base_url == "https://models.example.test/v1"


def test_legacy_key_is_exposed_as_pool_credential_without_leaking_secret(monkeypatch):
    monkeypatch.setattr(credential_module.secretstore, "encrypt", lambda value: f"enc:{value}")
    monkeypatch.setattr(credential_module.secretstore, "decrypt", lambda value: value.removeprefix("enc:"))
    router = _router({"mode": "cloud", "cloud": {
        "provider": "openai", "keys": {"openai": "enc:secret-value"}}})
    public = router.list_cloud_credentials("openai")
    assert public == [{
        "id": "legacy-primary", "label": "Primary", "priority": -1000,
        "enabled": True, "base_url": "", "source": "legacy", "status": "ready",
        "cooldown_until": 0, "failures": 0, "last_error": "",
    }]
    assert "secret-value" not in repr(public)
    assert router._credential_leases("openai")[0].secret == "secret-value"


def test_pool_rotation_skips_credentials_in_cooldown(monkeypatch):
    monkeypatch.setattr(credential_module.secretstore, "encrypt", lambda value: f"enc:{value}")
    monkeypatch.setattr(credential_module.secretstore, "decrypt", lambda value: value.removeprefix("enc:"))
    router = _router()
    router.credential_pools.save = lambda: True  # This fixture has no config path; test rotation independently.
    first = router.add_cloud_credential("openai", "one", label="one")
    router.add_cloud_credential("openai", "two", label="two")
    lease = router.credential_pools.leases("openai")[0]
    assert lease.credential_id == first["id"]
    router.credential_pools.mark_failure(lease, status_code=429, detail="retry-after: 60")
    assert router.credential_pools.leases("openai")[0].label == "two"


def test_failed_legacy_primary_cools_down_so_pool_can_take_over(monkeypatch):
    monkeypatch.setattr(credential_module.secretstore, "encrypt", lambda value: f"enc:{value}")
    monkeypatch.setattr(credential_module.secretstore, "decrypt", lambda value: value.removeprefix("enc:"))
    router = _router({"mode": "cloud", "cloud": {
        "provider": "openai", "keys": {"openai": "enc:old"}}})
    router.credential_pools.save = lambda: True
    router.add_cloud_credential("openai", "new", label="replacement")
    legacy = router.credential_pools.leases("openai")[0]
    assert legacy.source == "legacy"
    router.credential_pools.mark_failure(legacy, status_code=401, detail="expired")
    assert router.credential_pools.leases("openai")[0].label == "replacement"


@pytest.mark.asyncio
async def test_provider_fallback_only_happens_after_bounded_pre_output_retry(monkeypatch):
    """Cloud retries a transient route, then falls back before visible output.

    ``call_cloud_once`` lives on ``llm_cloud_stream`` (extracted from the
    router facade) — patch there, not a retired ``router._call_cloud_once``.
    """
    import llm_cloud_stream

    delays = []

    async def no_sleep(delay):
        delays.append(delay)

    monkeypatch.setattr(llm_cloud_stream.asyncio, "sleep", no_sleep)

    router = _router({"mode": "cloud", "cloud": {
        "provider": "openai", "fallback_chain": ["anthropic"]}})
    router._credential_leases = lambda provider: [
        CredentialLease(provider, provider, provider, "key", source="environment")]
    calls = []

    async def fake_call(router_arg, profile, lease, model, messages, sampling, json_mode,
                        image_b64, reasoning_budget, reasoning_sink,
                        tools=None, tool_call_sink=None, stream_diagnostics=None,
                        prompt_cache_identity=None):
        calls.append(profile.name)
        if profile.name == "openai":
            raise ProviderRequestError("openai", "rate limited", status_code=429)
        yield "fallback"

    monkeypatch.setattr(llm_cloud_stream, "call_cloud_once", fake_call)
    output = [token async for token in router._call_cloud(
        [], {}, tools=[IPYTHON_PROVIDER_SPEC]
    )]
    assert output == ["fallback"]
    assert calls == ["openai", "openai", "openai", "openai", "anthropic"]
    assert delays == [2.0, 4.0, 8.0]

    async def partial_then_fail(router_arg, profile, lease, model, messages, sampling,
                                json_mode, image_b64, reasoning_budget, reasoning_sink,
                                tools=None, tool_call_sink=None,
                                stream_diagnostics=None,
                                prompt_cache_identity=None):
        yield "partial"
        raise ProviderRequestError(profile.name, "connection lost")

    monkeypatch.setattr(llm_cloud_stream, "call_cloud_once", partial_then_fail)
    with pytest.raises(LocalEngineError, match="connection lost"):
        [token async for token in router._call_cloud(
            [], {}, tools=[IPYTHON_PROVIDER_SPEC]
        )]


@pytest.mark.asyncio
async def test_transient_cloud_retry_reuses_route_and_discards_failed_tool_fragments(
    monkeypatch,
):
    import llm_cloud_stream

    router = _router({"mode": "cloud", "cloud": {
        "provider": "openai", "fallback_chain": ["anthropic"]}})
    router._credential_leases = lambda provider: [
        CredentialLease(provider, provider, provider, "key", source="environment")
    ]
    calls = []
    delays = []
    sink = ToolCallAccumulator()

    async def no_sleep(delay):
        delays.append(delay)

    async def fake_call(router_arg, profile, lease, model, messages, sampling,
                        json_mode, image_b64, reasoning_budget, reasoning_sink,
                        tools=None, tool_call_sink=None, stream_diagnostics=None,
                        prompt_cache_identity=None):
        calls.append(profile.name)
        tool_call_sink.add_openai_delta([{
            "index": 0,
            "id": f"{profile.name}-{len(calls)}",
            "function": {
                "name": "discarded_tool" if len(calls) == 1 else "working_tool",
                "arguments": "{}",
            },
        }])
        if len(calls) == 1:
            raise ProviderRequestError(
                profile.name,
                "temporary unavailable",
                status_code=503,
            )
        stream_diagnostics.note_finish_reason("tool_calls")
        yield "ok"

    monkeypatch.setattr(llm_cloud_stream.asyncio, "sleep", no_sleep)
    monkeypatch.setattr(llm_cloud_stream, "call_cloud_once", fake_call)

    output = [token async for token in router._call_cloud(
        [], {}, tools=[IPYTHON_PROVIDER_SPEC], tool_call_sink=sink,
    )]

    assert output == ["ok"]
    assert calls == ["openai", "openai"]
    assert delays == [2.0]
    assert sink.actions() == [{
        "tool": "working_tool", "args": {}, "id": "openai-2",
    }]


@pytest.mark.asyncio
async def test_xai_oauth_request_validation_uses_responses_coordinate(monkeypatch):
    router = _router({
        "mode": "cloud",
        "cloud": {
            "provider": "xai",
            "xai_model": "grok-4.6",
            "xai_credential_policy": "subscription_first",
        },
    })
    router.has_oauth = lambda provider: provider == "xai"

    async def fresh(_provider):
        return True

    router.ensure_oauth_fresh = fresh
    router._credential_leases = lambda provider: [
        CredentialLease(provider, "oauth", "Subscription", "token", source="oauth")
    ]
    validated = []
    router.validate_model_request = lambda **kwargs: validated.append(kwargs) or {}

    async def fake_call(
        router_arg, profile, lease, model, messages, sampling, json_mode,
        image_b64, reasoning_budget, reasoning_sink, tools=None,
        tool_call_sink=None, stream_diagnostics=None,
        prompt_cache_identity=None,
    ):
        yield "ok"

    import llm_cloud_stream

    monkeypatch.setattr(llm_cloud_stream, "call_cloud_once", fake_call)
    output = [token async for token in router._call_cloud(
        [], {}, tools=[IPYTHON_PROVIDER_SPEC],
    )]

    assert output == ["ok"]
    assert validated[0]["adapter"] == "xai.responses"


@pytest.mark.asyncio
async def test_failed_cloud_attempt_cannot_contaminate_tool_calls(monkeypatch):
    import llm_cloud_stream

    router = _router({"mode": "cloud", "cloud": {
        "provider": "openai", "fallback_chain": ["anthropic"]}})
    router._credential_leases = lambda provider: [
        CredentialLease(provider, provider, provider, "key", source="environment")]
    sink = ToolCallAccumulator()
    diagnostics = StreamDiagnostics()

    async def fake_call(router_arg, profile, lease, model, messages, sampling,
                        json_mode, image_b64, reasoning_budget, reasoning_sink,
                        tools=None, tool_call_sink=None, stream_diagnostics=None,
                        prompt_cache_identity=None):
        tool_call_sink.add_openai_delta([{
            "index": 0,
            "id": f"{profile.name}-call",
            "function": {
                "name": "failed_tool" if profile.name == "openai" else "working_tool",
                "arguments": "{}",
            },
        }])
        if profile.name == "openai":
            raise ProviderRequestError("openai", "pre-output authentication failure", status_code=401)
        stream_diagnostics.note_finish_reason("tool_calls")
        yield "ok"

    monkeypatch.setattr(llm_cloud_stream, "call_cloud_once", fake_call)
    output = [token async for token in router._call_cloud(
        [], {}, tools=[IPYTHON_PROVIDER_SPEC], tool_call_sink=sink,
        stream_diagnostics=diagnostics)]

    assert output == ["ok"]
    assert sink.actions() == [{
        "tool": "working_tool", "args": {}, "id": "anthropic-call"}]
    assert diagnostics.provider == "anthropic"
    assert diagnostics.finish_reason == "tool_calls"


@pytest.mark.asyncio
async def test_cloud_discards_failed_attempt_reasoning_before_fallback(monkeypatch):
    import llm_cloud_stream

    router = _router({"mode": "cloud", "cloud": {
        "provider": "openai", "fallback_chain": ["anthropic"]}})
    router._credential_leases = lambda provider: [
        CredentialLease(provider, provider, provider, "key", source="environment")]
    calls = []
    reasoning = []

    async def fake_call(router_arg, profile, lease, model, messages, sampling,
                        json_mode, image_b64, reasoning_budget, reasoning_sink,
                        tools=None, tool_call_sink=None, stream_diagnostics=None,
                        prompt_cache_identity=None):
        calls.append(profile.name)
        reasoning_sink("visible reasoning")
        raise ProviderRequestError(profile.name, "failed after reasoning", status_code=401)
        yield

    monkeypatch.setattr(llm_cloud_stream, "call_cloud_once", fake_call)
    with pytest.raises(LocalEngineError, match="failed after reasoning"):
        _ = [token async for token in router._call_cloud(
            [], {}, tools=[IPYTHON_PROVIDER_SPEC],
            reasoning_sink=reasoning.append)]

    assert calls == ["openai", "anthropic"]
    assert reasoning == []

@pytest.mark.asyncio
@pytest.mark.parametrize("provider,model,adapter", [
    ("anthropic", "claude-sonnet-4-6", "anthropic.messages"),
    ("gemini", "gemini-2.5-flash", "gemini.generate_content"),
])
async def test_api_key_enables_native_python_chat_without_subscription(provider, model, adapter, monkeypatch, tmp_path):
    import httpx
    from session_catalog.profiles import ACTION_SURFACE
    from session_catalog.support import UnsupportedModelRoute
    from tests.test_provider_parity_hunt import _router

    secret = "synthetic-workspace-api-key"
    router = _router(tmp_path)
    route = {"mode": "cloud", "provider": provider, "model": model}
    coordinate = {"profile": ACTION_SURFACE, "provider": provider, "model": model, "adapter": adapter}
    for var in router.provider_profile(provider).env_vars:
        monkeypatch.delenv(var, raising=False)
    router.set_oauth_tokens(provider, access_token="synthetic-unrelated-grant", refresh_token="synthetic-unrelated-refresh")
    assert not router.has_oauth(provider)
    assert not await router.ensure_oauth_fresh(provider)
    with pytest.raises(UnsupportedModelRoute):
        router._support_matrix.validate(**coordinate)
    credential = router.add_cloud_credential(provider, secret)
    assert router._support_matrix.validate(**coordinate).status == "developer"
    router.set_cloud_credential_enabled(provider, credential["id"], False)
    info = next(p for p in router.list_provider_info() if p["name"] == provider)
    assert not info["api_key_configured"] and not info["configured"] and info["credential_count"] == 1
    router.set_cloud_credential_enabled(provider, credential["id"], True)
    assert not router.oauth_status(provider)["connected"]
    def upstream(request):
        payload = json.loads(request.content)
        assert "authorization" not in request.headers
        if provider == "anthropic":
            assert str(request.url) == "https://api.anthropic.com/v1/messages"
            assert request.headers["x-api-key"] == secret
            assert payload["tools"][0]["name"] == "ipython"
            events = [
                {"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "id": "test-call", "name": "ipython", "input": {}}},
                {"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": '{"code":"6 * 7"}'}},
                {"type": "content_block_stop", "index": 0},
                {"type": "message_delta", "delta": {"stop_reason": "tool_use"}},
                {"type": "message_stop"},
            ]
        else:
            assert request.url.host == "generativelanguage.googleapis.com" and request.headers["x-goog-api-key"] == secret
            assert "x-goog-user-project" not in request.headers and "key" not in request.url.params
            assert payload["tools"][0]["functionDeclarations"][0]["name"] == "ipython"
            events = [{"candidates": [{"content": {"parts": [{"functionCall": {"name": "ipython", "args": {"code": "6 * 7"}}}]}, "finishReason": "STOP"}]}]
        return httpx.Response(200, text="".join("data: " + json.dumps(event) + "\n\n" for event in events))
    client = httpx.AsyncClient
    monkeypatch.setattr(httpx, "AsyncClient", lambda *a, **kw: client(*a, transport=httpx.MockTransport(upstream), **kw))
    sink = ToolCallAccumulator()
    with router.bind_model_route(route):
        _ = [token async for token in router.stream([{"role": "user", "content": "Multiply six by seven"}],
            tools=[IPYTHON_PROVIDER_SPEC], tool_call_sink=sink)]
    action, = sink.actions()
    assert action["tool"] == "ipython" and action["args"]["code"] == "6 * 7"
    router.replace_support_matrix([{**coordinate, "status": "revoked"}])
    with pytest.raises(UnsupportedModelRoute, match="revoked"):
        router._support_matrix.validate(**coordinate)
    router.replace_support_matrix([])
    router.remove_cloud_credential(provider, credential["id"])
    with pytest.raises(UnsupportedModelRoute):
        router._support_matrix.validate(**coordinate)
    await router._manifest_bus.stop()

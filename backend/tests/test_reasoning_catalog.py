"""Reasoning selections survive the actual adapter without contacting any service."""

import json

import httpx
import pytest

import llm_cloud_stream as cloud
from llm_router import LLMRouter
from model_providers import CredentialLease
from model_runtime.request_manifest_projection import _generation
from model_runtime.request_policy import project_reasoning_policy
from tests.test_model_request_adapter_hooks import _install_transport, _wire_payload


@pytest.mark.parametrize("provider,model,effort,expected", [
    ("opencode-go", "gpt-6-luna", "xhigh", {"reasoning": {"effort": "xhigh"}}),
    ("opencode-go", "crouton-alpha-free", "minimal", {"reasoning": {"effort": "minimal"}}),
    ("opencode-go", "glm-5.3", "max", {"reasoning_effort": "max"}),
    ("opencode-go", "kimi-k3.1-pro", "low", {"reasoning_effort": "low"}),
    ("opencode-go", "qwen4-max", "xhigh", {"thinking": {"type": "enabled"}, "output_config": {"effort": "xhigh"}}),
    ("opencode-go", "qwen3.8-flash", "off", {"thinking": {"type": "disabled"}}),
    ("opencode-zen", "kimi-k3.1-pro", "high", {"reasoning_effort": "high"}),
    ("kimi-coding", "kimi-k3.1-pro", "max", {"reasoning_effort": "max"}),
    ("anthropic", "claude-sonnet-4-6", "low", {"thinking": {"type": "adaptive"}, "output_config": {"effort": "low"}}),
    ("gemini", "gemini-3.1-pro-preview", "medium", {"generationConfig": {"thinkingConfig": {"thinkingLevel": "medium"}}}),
    ("google-antigravity", "gemini-3-flash-preview", "minimal",
     {"generationConfig": {"thinkingConfig": {"thinkingLevel": "minimal"}}}),
    ("opencode-go", "gemini-4-argon", "high", {"generationConfig": {"thinkingConfig": {"thinkingLevel": "high"}}}),
    ("deepseek", "deepseek-v4-flash", "off", {"thinking": {"type": "disabled"}}),
    ("zai", "glm-5.2", "max", {"thinking": {"type": "enabled"}, "reasoning_effort": "max"}),
    ("openai", "gpt-5.5", "xhigh", {"reasoning_effort": "xhigh"}),
])
async def test_exact_effort_survives_cloud_dispatch(tmp_path, monkeypatch, provider, model, effort, expected):
    router = LLMRouter({"mode": "cloud", "cloud": {"provider": provider}}, str(tmp_path))
    profile = router.provider_profile(provider)
    wire = profile.for_model(model)
    if wire.api_style == "anthropic":
        events = [{"type": "content_block_delta", "delta": {"type": "text_delta", "text": "done"}},
                  {"type": "message_delta", "delta": {"stop_reason": "end_turn"}}, {"type": "message_stop"}]
    elif wire.api_style == "gemini":
        events = [{"candidates": [{"content": {"parts": [{"text": "done"}]}, "finishReason": "STOP"}]}]
    elif wire.wire_transport == "responses":
        events = [{"type": "response.output_text.delta", "delta": "done"},
                  {"type": "response.completed", "response": {"output": []}}]
    else:
        events = [{"choices": [{"delta": {"content": "done"}, "finish_reason": "stop"}]}]
    if provider == "google-antigravity":
        monkeypatch.setattr(router, "_oauth_rec", lambda _: {"project_id": "fixture-project"})
        events = [{"response": event} for event in events]
    captured = _install_transport(monkeypatch, cloud, "".join("data: " + json.dumps(e) + "\n\n" for e in events))
    assert effort in router.reasoning_efforts(provider, model)
    with router.bind_model_route({"mode": "cloud", "provider": provider, "model": model, "reasoning_effort": effort}):
        result = [part async for part in cloud.call_cloud_once(
            router, profile, CredentialLease(provider, "test", "Test", "fake", source="api_key"), model,
            [{"role": "user", "content": "Test"}], {"max_tokens": 100}, False, None, None,
        )]
    assert result == ["done"]
    payload = _wire_payload(captured)
    transport = "generate_content" if wire.api_style == "gemini" else "chat_completions"
    if provider == "google-antigravity":
        transport = "cloud_code_assist"
    receipt = _generation(payload, transport, 0)
    if provider == "google-antigravity":
        assert payload["model"] == model and payload["project"] == "fixture-project"
        payload = payload["request"]
    assert receipt["reasoning_effort"] == (None if effort == "off" else effort)
    if "thinking" in expected:
        assert receipt["thinking_enabled"] == (effort != "off")
    if "generationConfig" in expected:
        assert payload["generationConfig"]["thinkingConfig"] == expected["generationConfig"]["thinkingConfig"]
    else:
        fields = {"reasoning_effort", "reasoning", "thinking", "output_config"}
        assert {key: payload[key] for key in fields & payload.keys()} == expected


def _project(router, provider, model, **selection):
    result = {}
    with router.bind_model_route({"mode": "cloud", "provider": provider, "model": model, **selection}):
        project_reasoning_policy(router, router.provider_profile(provider), model, result, None)
    return result


def test_exact_match_managed_and_unknown_models_receive_no_invented_controls(tmp_path):
    router = LLMRouter({}, str(tmp_path))
    assert router.model_reasoning_options("opencode-go", "iceman-contributor-free") == {
        "reasoning_supported": True, "reasoning_efforts": [],
    }
    for model in ("iceman-contributor-free", "kimi-k3.1-pro-free", "gpt-unknown"):
        assert not router.reasoning_efforts("opencode-go", model)
        assert _project(router, "opencode-go", model, reasoning_effort="max") == {}
    assert _project(router, "opencode-go", "kimi-k3.1-pro") == {"reasoning_effort": "max"}


async def test_openrouter_catalog_distinguishes_missing_null_and_mandatory(monkeypatch, tmp_path):
    monkeypatch.setenv("OPENROUTER_API_KEY", "test-only")
    router = LLMRouter({}, str(tmp_path))
    rows = [
        {"id": "optional", "reasoning": {"supported_efforts": None, "mandatory": False, "default_effort": "high"}},
        {"id": "fixed", "reasoning": {"supported_efforts": ["low", "max", "none", "bad"], "mandatory": True}},
        {"id": "switch", "reasoning": {"mandatory": False, "default_enabled": True}},
        {"id": "off", "reasoning": {"mandatory": False, "supported_efforts": ["high"], "default_enabled": False}},
        {"id": "plain", "supported_parameters": ["temperature"]},
    ]
    original = httpx.AsyncClient
    def respond(request):
        assert str(request.url) == "https://openrouter.ai/api/v1/models"
        return httpx.Response(200, json={"data": rows})
    monkeypatch.setattr(httpx, "AsyncClient", lambda **kw: original(transport=httpx.MockTransport(respond), **kw))
    assert await router.list_cloud_models("openrouter") == sorted(row["id"] for row in rows)
    assert router.reasoning_efforts("openrouter", "optional") == ("none", "minimal", "low", "medium", "high", "xhigh", "max")
    assert _project(router, "openrouter", "optional") == {"reasoning": {"effort": "high"}}
    assert router.reasoning_efforts("openrouter", "fixed") == ("low", "max")
    assert _project(router, "openrouter", "fixed", reasoning_effort="none") == {}
    assert _project(router, "openrouter", "fixed", reasoning_effort="max") == {"reasoning": {"effort": "max"}}
    assert router.model_reasoning_options("openrouter", "switch")["reasoning_toggle"]
    assert _project(router, "openrouter", "switch", reasoning_enabled=False) == {"reasoning": {"enabled": False}}
    assert _project(router, "openrouter", "off") == {"reasoning": {"enabled": False}}
    assert _project(router, "openrouter", "off", reasoning_effort="high") == {"reasoning": {"effort": "high"}}
    assert _project(router, "openrouter", "plain", reasoning_effort="high") == {}
    rows[:] = [{"id": "fixed", "reasoning": {"mandatory": True}}]
    await router.list_cloud_models("openrouter")
    assert not router.reasoning_efforts("openrouter", "fixed")
    assert not router.reasoning_efforts("openrouter", "optional")


def test_go_and_zen_have_distinct_controls_and_go_supports_toggle_only(tmp_path):
    router = LLMRouter({}, str(tmp_path))
    assert router.reasoning_efforts("opencode-go", "kimi-k3") == ("max",)
    assert router.reasoning_efforts("opencode-zen", "kimi-k3") == ("off", "low", "high", "max")
    assert router.reasoning_efforts("opencode-go", "deepseek-v4-pro") == ("high", "max")
    assert router.reasoning_efforts("opencode-zen", "deepseek-v4-pro") == ("off", "high", "max")
    assert router.model_reasoning_options("opencode-go", "longcat-2.5") == {
        "reasoning_supported": True, "reasoning_toggle": True, "reasoning_efforts": [],
    }
    assert _project(router, "opencode-go", "longcat-2.5", reasoning_enabled=False) == {"thinking": {"type": "disabled"}}
    assert _project(router, "opencode-go", "longcat-2.5", reasoning_enabled=True) == {"thinking": {"type": "enabled"}}


def test_openrouter_restart_preserves_selections_without_offering_unknown_controls(tmp_path):
    from model_runtime.context import normalize_model_route
    router = LLMRouter({}, str(tmp_path))
    route = {"mode": "cloud", "provider": "openrouter", "model": "org/model"}
    assert normalize_model_route(router, route) == route
    assert _project(router, "openrouter", "org/model") == {}
    assert _project(router, "openrouter", "org/model", reasoning_effort="off") == {"reasoning": {"enabled": False}}
    assert _project(router, "openrouter", "org/model", reasoning_enabled=True) == {"reasoning": {"enabled": True}}
    assert _project(router, "openrouter", "org/model", reasoning_effort="none") == {"reasoning": {"effort": "none"}}

"""Cumulative sparse usage events must reach the Goal and request ledger together."""

import asyncio
import json
from types import SimpleNamespace

import pytest

import llm_cloud_stream as cloud
from llm_usage import merge_reported_usage
from model_runtime.request_manifest import begin_model_call, end_model_call
from model_runtime.usage_ledger import ModelUsageLedger
from run_context import Variant1RunContext
from test_chat_goal_usage import request, services
from test_cloud_stream_reliability import _client_for, _router, _StreamResponse


@pytest.mark.parametrize("cancelled", [False, True])
@pytest.mark.parametrize("repeat_prompt", [False, True])
async def test_sparse_frames_keep_cache_and_free_cost(tmp_path, monkeypatch, cancelled, repeat_prompt):
    goals, _ = services(tmp_path)
    router = _router()
    ledger = ModelUsageLedger(tmp_path / "usage.sqlite3")
    router._manifest_bus.usage_ledger = ledger
    router.goal_usage_for_request = goals.request_usage
    goal, _ = goals.store.create("owner", "Fixture", token_budget=50)
    ctx = Variant1RunContext.create(
        source="chat", work_scope={"chat_id": "owner", "goal_id": goal.goal_id},
    )
    token = begin_model_call(requested_route="cloud", selected_mode="cloud")
    ref = await request(router, ctx, "openai")
    first = {"prompt_tokens": 60, "prompt_tokens_details": {"cached_tokens": 40}, "cost": 0}
    last = {"completion_tokens": 5, "prompt_tokens_details": {"cache_write_tokens": 3}}
    if repeat_prompt:
        last["prompt_tokens"] = 60

    class Response(_StreamResponse):
        async def aiter_lines(self):
            yield "data: " + json.dumps({"usage": first, "choices": []})
            yield "data: " + json.dumps({"usage": last, "choices": []})
            if cancelled:
                raise asyncio.CancelledError()
            yield 'data: {"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]}'
            yield "data: [DONE]"

    monkeypatch.setattr(cloud.httpx, "AsyncClient", _client_for(Response([])))
    monkeypatch.setattr(cloud, "model_request_event_hooks", lambda *a, **kw: SimpleNamespace(request_ref=ref))
    try:
        try:
            output = [piece async for piece in cloud.call_openai(
                router, [{"role": "user", "content": "fixture"}], {"max_tokens": 32}, "fake",
            )]
        except asyncio.CancelledError:
            assert cancelled
        else:
            assert not cancelled and output == ["done"]
    finally:
        end_model_call(token, outcome="cancelled" if cancelled else "completed")
        await router._manifest_bus.flush_ledger()
        await router._manifest_bus.stop()
    current = goals.store.get(goal.goal_id)
    assert current.tokens_used == 25 and current.status != "budget_limited"
    usage = ledger.get(ref["manifest_id"])["usage"]
    assert usage["cached_input_tokens"] == 40 and usage["cache_write_input_tokens"] == 3
    assert usage["input_tokens"] == 60 and usage["output_tokens"] == 5
    assert usage["uncached_input_tokens"] == 20
    assert usage["cost_usd"] == 0 and "cost_usd" in usage["reported_fields"]


def test_partial_usage_preserves_only_reported_numbers_and_accepts_alias_corrections():
    first = merge_reported_usage({}, {
        "input_tokens": 40, "cost_usd": 2, "input_tokens_details": {"cached_tokens": 30},
        "private": "must not be kept",
    })
    final = merge_reported_usage(first, {
        "prompt_tokens": 0, "cost": 0, "cached_tokens": 0,
        "completion_tokens": 0, "completion_tokens_details": {"private": "also ignored"},
    })
    assert final == {"prompt_tokens": 0, "completion_tokens": 0, "cached_tokens": 0, "cost": 0}
    assert merge_reported_usage(first, {"input_tokens": None, "cost_usd": None}) == first

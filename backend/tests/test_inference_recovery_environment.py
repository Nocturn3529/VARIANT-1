"""A rejected local credential cannot turn a model request into a cloud fallback."""

from contextlib import asynccontextmanager

import pytest

from model_runtime.context import LocalModelMismatch
from model_runtime.external_runtime import ExternalOpenAIRuntime
from tests.test_provider_recovery import BACKUP, PRIMARY, consume, router


LOCAL = {"mode": "local", "provider": "local", "model": "fixture"}


def stub(tmp_path, monkeypatch, *, auxiliary=False):
    result = router(tmp_path, monkeypatch, auxiliary_routes={"internal_prose": [BACKUP]} if auxiliary else {})
    result.engine = ExternalOpenAIRuntime("vllm", {
        "inference": {"runtimes": {"vllm": {"model": "fixture", "endpoint": "http://127.0.0.1:9"}}},
    })
    calls = []

    async def selected(_messages, **options):
        calls.append(options["route"])
        yield "synthetic"

    monkeypatch.setattr(result, "_stream_selected", selected)
    return result, calls


@pytest.mark.asyncio
@pytest.mark.parametrize("case", [
    "unready", "cooldown", "auxiliary", "change", "no-recovery", "gate-change",
])
async def test_reserved_local_reference_cannot_reach_a_provider(tmp_path, monkeypatch, case):
    result, calls = stub(tmp_path, monkeypatch, auxiliary=case == "auxiliary")
    if case == "cooldown":
        monkeypatch.setattr(result._recovery_cooldowns, "remaining", lambda key: 1 if key[0] == "local" else 0)
    if case == "gate-change":
        @asynccontextmanager
        async def gate():
            result.engine.api_key_env = "VARIANT1_SECRETSTORE_KEY"
            yield
        monkeypatch.setattr(result, "_local_gate", gate, raising=False)
    elif case != "change":
        result.engine.api_key_env = "Variant1_Rust_Example"
    try:
        with result.bind_model_route(LOCAL, allow_recovery=case != "no-recovery"):
            if case == "change":
                result.engine.api_key_env = "VARIANT1_SECRETSTORE_KEY"
            await consume(result, recovery_profile="internal_prose" if case == "auxiliary" else None)
    except LocalModelMismatch as exc:
        assert "reserved" in str(exc)
    else:
        pytest.fail(f"unexpected provider selection: {calls}")
    assert not calls
    assert result.bound_model_route() is None


@pytest.mark.asyncio
async def test_unbound_local_request_also_checks_when_recovery_is_disabled(tmp_path, monkeypatch):
    result, calls = stub(tmp_path, monkeypatch)
    monkeypatch.setattr(result, "provider_recovery_policy", lambda: {"enabled": False})
    result.engine.api_key_env = "VARIANT1_SECRETSTORE_KEY"
    with pytest.raises(LocalModelMismatch, match="reserved"):
        await consume(result, route="local")
    assert not calls


@pytest.mark.asyncio
async def test_unused_invalid_local_reference_does_not_block_an_explicit_cloud_route(tmp_path, monkeypatch):
    result, calls = stub(tmp_path, monkeypatch)
    result.engine.api_key_env = "Variant1_Rust_Example"
    with result.bind_model_route(PRIMARY):
        assert await consume(result) == ["synthetic"]
    assert calls == ["cloud"]

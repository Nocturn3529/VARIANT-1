"""Failed custom endpoint edits must not leak into a later preference save."""

from copy import deepcopy
from pathlib import Path
from types import SimpleNamespace

import pytest

import llm_router_config
from llm_router import LLMRouter
from model_providers import credentials
from test_provider_center_backend import _router
import ws_config


ENDPOINT = {
    "name": "Fixture", "base_url": "http://localhost:9911/v1", "model": "fixture",
    "context_length": 8192,
}


@pytest.mark.parametrize("operation", ["save", "activate", "remove", "replace_key"])
async def test_endpoint_failure_rolls_back_and_stays_rolled_back(tmp_path, monkeypatch, operation):
    monkeypatch.setattr(credentials.secretstore, "encrypt", lambda value: "fixture:" + value)
    monkeypatch.setattr(credentials.secretstore, "decrypt", lambda value: value.removeprefix("fixture:"))
    router, path = _router(tmp_path)
    router.commit_default_model_route("local")
    endpoint_id = "custom-fixture"
    if operation != "save":
        router.save_custom_endpoint({
            **ENDPOINT, "make_default": operation == "remove",
            "api_key": "old" if operation == "replace_key" else "",
        })
    before = path.read_bytes()
    prior_list = router.list_custom_endpoints()
    prior_cfg = deepcopy(router.cfg)
    prior_registry = router.provider_registry
    baseline = deepcopy(router._config_baseline)
    prior_runtime = deepcopy(router.credential_pools._runtime_status)
    original = llm_router_config.os.replace
    attempts = []

    def fail_once(source, target):
        if Path(target) == path:
            attempts.append(Path(target))
            if len(attempts) == 1:
                assert router.cfg == prior_cfg
                assert router.provider_registry is prior_registry
                raise OSError("fixture replacement refused")
        return original(source, target)

    monkeypatch.setattr(llm_router_config.os, "replace", fail_once)
    handlers = {}
    ws_config.register(lambda *names: lambda fn: handlers.update(dict.fromkeys(names, fn)) or fn)
    frames = []

    async def send_json(frame):
        frames.append(frame)

    action = "save" if operation == "replace_key" else operation
    endpoint = {**ENDPOINT, "id": endpoint_id, "make_default": True, "model": "other"}
    if operation == "replace_key":
        endpoint["api_key"] = "replacement"
    await handlers[f"cloud:custom-endpoint:{action}"](
        SimpleNamespace(router=router), SimpleNamespace(send_json=send_json), None,
        {"id": endpoint_id, "endpoint": endpoint, "request_id": "fixture"},
    )
    assert frames[0]["type"] == "cloud:custom-endpoint:error"
    assert "fixture replacement refused" in frames[0]["error"]
    assert attempts == [path]
    assert path.read_bytes() == before
    assert router.mode == prior_cfg["mode"] and router.cfg == prior_cfg
    assert router.provider_registry is prior_registry
    assert router._config_baseline == baseline
    assert router.credential_pools._runtime_status == prior_runtime
    router.set_local_prewarm(True)
    reloaded = LLMRouter(llm_router_config.load_llm_config(str(path)), str(tmp_path), str(path))
    assert reloaded.local_prewarm
    assert reloaded.mode == prior_cfg["mode"]
    assert reloaded.cloud_provider == router.cloud_provider
    assert reloaded.list_custom_endpoints() == prior_list
    assert reloaded.credential_pools.snapshot(endpoint_id) == router.credential_pools.snapshot(endpoint_id)
    if operation == "replace_key":
        assert reloaded.credential_pools.leases(endpoint_id)[0].secret == "old"

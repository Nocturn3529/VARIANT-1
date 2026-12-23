"""Host settings are never credentials for inference endpoints."""

from copy import deepcopy
import json
import os

import httpx
import pytest

from model_runtime.context import LocalModelMismatch
from model_runtime.external_runtime import ExternalOpenAIRuntime
from model_runtime.remote_nodes import RemoteNodeManager, node_request_headers
from model_runtime.runtime_catalog import configure_runtime, runtime_catalog
from model_runtime.runtime_recipes import RuntimeRecipeManager
from tests.test_rust_host import BINARY, native_session, running


PRIVATE = ("VARIANT1_SECRETSTORE_KEY", "vArIaNt1_RuSt_Fixture")
PUBLIC = "MODEL_EXAMPLE_VARIABLE"
BASE = "http://127.0.0.1:63231"


def configuration(key):
    return {"inference": {"runtimes": {"vllm": {
        "endpoint": BASE, "model": "example", "api_key_env": key,
    }}}}


def old_nodes(tmp_path, key):
    path = tmp_path / "data/inference/remote_nodes.json"
    path.parent.mkdir(parents=True)
    row = {"id": "saved", "name": "Example", "base_url": BASE, "api_key_env": key}
    path.write_text(json.dumps({"version": 1, "items": [row]}), encoding="utf-8")
    return path, path.read_bytes()


@pytest.fixture
def observed(monkeypatch):
    reads, requests = [], []
    client = httpx.AsyncClient

    def lookup(name, default=None):
        if name in (*PRIVATE, PUBLIC):
            reads.append(name)
            return "private-fixture" if name in PRIVATE else "ordinary-fixture"
        return default

    def respond(request):
        requests.append((request.method, request.url.path))
        return httpx.Response(200, json={"data": [{"id": "example"}]})

    monkeypatch.setattr(os, "getenv", lookup)
    monkeypatch.setattr(httpx, "AsyncClient", lambda **kw: client(**kw, transport=httpx.MockTransport(respond)))
    return reads, requests


@pytest.mark.parametrize("key", PRIVATE)
def test_passive_runtime_catalog_and_save_do_not_resolve_reserved_settings(tmp_path, observed, key):
    cfg = configuration(key)
    before = deepcopy(cfg)
    item = next(row for row in runtime_catalog(cfg)["items"] if row["id"] == "vllm")
    assert not item["credential_available"]
    with pytest.raises(ValueError, match="reserved"):
        configure_runtime(cfg, "vllm", {"api_key_env": key})
    assert cfg == before
    nodes = RemoteNodeManager(str(tmp_path))
    with pytest.raises(ValueError, match="reserved"):
        nodes.save({"base_url": BASE, "api_key_env": key})
    assert not (tmp_path / "data/inference/remote_nodes.json").exists()
    assert observed == ([], [])


@pytest.mark.asyncio
@pytest.mark.parametrize("key", PRIVATE)
async def test_external_model_rejects_invalid_reference_before_lookup_or_request(observed, key):
    engine = ExternalOpenAIRuntime("vllm", configuration(key))
    assert not (await engine.probe())["ready"]
    with pytest.raises(LocalModelMismatch, match="reserved"):
        await engine.start()
    with pytest.raises(LocalModelMismatch, match="reserved"):
        _ = engine.request_headers
    engine.ready = True
    assert await engine.count_tokens("test") is None
    assert await engine.count_prompt_tokens({"messages": []}) is None
    assert observed == ([], [])


@pytest.mark.asyncio
@pytest.mark.parametrize("key", PRIVATE)
async def test_saved_node_requires_explicit_correction_before_use(tmp_path, observed, key):
    path, before = old_nodes(tmp_path, key)
    nodes = RemoteNodeManager(str(tmp_path))
    assert not (await nodes.probe("saved"))["ready"]
    with pytest.raises(ValueError, match="reserved"):
        await nodes.launch("saved", "recipe")
    with pytest.raises(ValueError, match="reserved"):
        await nodes.evict("saved")
    assert path.read_bytes() == before
    assert not nodes.save({"id": "saved", "api_key_env": ""})["api_key_env"]
    assert node_request_headers(nodes.get("saved")) == {}
    assert observed == ([], [])


@pytest.mark.asyncio
async def test_incompatible_saved_node_cannot_evict_active_engine(tmp_path, observed, monkeypatch):
    old_nodes(tmp_path, PRIVATE[0])
    nodes = RemoteNodeManager(str(tmp_path))
    manager = RuntimeRecipeManager(str(tmp_path), None, nodes, None)
    manager.active_recipe_id = "active"

    async def no_eviction(**_):
        pytest.fail("changed the active model")

    monkeypatch.setattr(manager, "_evict_unlocked", no_eviction)
    recipe = {"id": "remote", "runtime_id": "vllm", "node_id": "saved", "model": "example"}
    with pytest.raises(ValueError, match="reserved"):
        await manager._launch_owned(recipe)
    assert manager.active_recipe_id == "active"
    assert observed == ([], [])


def test_explicit_public_name_stays_usable(observed):
    headers = {"Authorization": "Bearer ordinary-fixture"}
    assert node_request_headers({"api_key_env": PUBLIC}) == headers
    assert ExternalOpenAIRuntime("vllm", configuration(PUBLIC)).request_headers == headers
    assert observed == ([PUBLIC, PUBLIC], [])


@pytest.mark.skipif(not BINARY, reason="requires the native Rust host")
def test_native_node_edits_reject_reserved_references_without_changing_history(tmp_path):
    path, before = old_nodes(tmp_path, PRIVATE[0])
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        for index, key in enumerate(PRIVATE):
            ticket = f"guard-{index}"
            ws.send(json.dumps({"type": "inference:node:save", "request_id": ticket,
                                "node": {"base_url": BASE, "api_key_env": key}}))
            for _ in range(16):
                reply = json.loads(ws.recv(timeout=4))
                if reply.get("request_id") == ticket:
                    break
            assert reply.get("request_id") == ticket and reply["type"] == "error"
            assert reply["error"] == "inference_change_rejected"
            assert key not in json.dumps(reply)
    assert path.read_bytes() == before

"""An inference credential is only valid for its selected destination."""

import asyncio
from copy import deepcopy
import json
from types import SimpleNamespace

import httpx
import pytest

from model_runtime.remote_nodes import RemoteNodeManager
from model_runtime.runtime_catalog import configure_runtime, runtime_config
from model_runtime.runtime_recipes import RuntimeRecipeManager
from tests.test_rust_host import BINARY, native_session, running
from tests.test_rust_host_recipes import edit


MODEL = "http://127.0.0.1:63231/model"
CONTROL = "http://127.0.0.1:63232/control"
OTHER = "http://127.0.0.1:63233/replacement"
KEY = "FIXTURE_MODEL_ACCESS"
NODE = {"base_url": MODEL, "management_url": CONTROL, "api_key_env": KEY}


def unreviewed(node, field):
    change = {"id": node["id"], field: OTHER}
    return [
        change,
        {**node, **change},
        {**change, "api_key_env": "FIXTURE_OTHER"},
        {**change, "api_key_env": None},
        {**change, "api_key_env": "  "},
    ]


@pytest.mark.parametrize("field", ["base_url", "management_url"])
def test_node_credentials_require_a_separate_choice_at_the_new_address(tmp_path, field):
    nodes = RemoteNodeManager(str(tmp_path))
    node = nodes.save(NODE)
    path = tmp_path / "data/inference/remote_nodes.json"
    raw = path.read_bytes()
    nodes.probes[node["id"]] = {"ready": True}
    for patch in unreviewed(node, field):
        with pytest.raises(ValueError, match="credential"):
            nodes.save(patch)
        assert path.read_bytes() == raw and nodes.get(node["id"]) == node
        assert nodes.probes[node["id"]]["ready"]
    assert nodes.save({"id": node["id"], field: node[field] + "/v1/"})["api_key_env"] == KEY
    assert not nodes.probes
    off = nodes.save({"id": node["id"], "enabled": False})
    assert not off["enabled"] and off["api_key_env"] == KEY
    nodes.save({**off, field: OTHER, "api_key_env": ""})
    reopened = RemoteNodeManager(str(tmp_path))
    assert not reopened.get(node["id"])["api_key_env"]
    with pytest.raises(ValueError, match="credential"):
        reopened.save(node)
    assigned = reopened.save({"id": node["id"], "api_key_env": "NEW_FIXTURE"})
    assert assigned[field] == OTHER and assigned["api_key_env"] == "NEW_FIXTURE"
    assert reopened.remove(node["id"])


@pytest.mark.parametrize("field", ["base_url", "management_url"])
@pytest.mark.skipif(not BINARY, reason="requires the native Rust host")
def test_native_node_edits_do_not_authorize_a_python_credential_on_rollback(tmp_path, field):
    node = RemoteNodeManager(str(tmp_path)).save(NODE)
    path = tmp_path / "data/inference/remote_nodes.json"
    raw = path.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        for i, patch in enumerate(unreviewed(node, field)):
            ticket = f"origin-{i}"
            ws.send(json.dumps({"type": "inference:node:save", "request_id": ticket, "node": patch}))
            for _ in range(16):
                reply = json.loads(ws.recv(timeout=4))
                if reply.get("request_id") == ticket:
                    break
            assert reply.get("request_id") == ticket and reply["type"] == "error"
            assert reply["error"] == "inference_change_rejected"
            assert KEY not in json.dumps(reply) and path.read_bytes() == raw
        edit(ws, "node:save", "node", node={"id": node["id"], field: node[field] + "/v1/"})
        edit(ws, "node:save", "node", node={"id": node["id"], "enabled": False})
        saved = json.loads(path.read_text())["items"][0]
        assert not saved["enabled"] and saved["api_key_env"] == KEY
        edit(ws, "node:save", "node", node={**saved, field: OTHER, "api_key_env": ""})
    recovered = RemoteNodeManager(str(tmp_path)).get(node["id"])
    assert recovered[field] == OTHER and not recovered["api_key_env"]


@pytest.mark.parametrize("name", [{}, {"api_key_env": KEY}, {"api_key_env": "OTHER_FIXTURE"},
                                  {"api_key_env": None}, {"api_key_env": " "}])
def test_runtime_configuration_cannot_carry_a_credential_to_a_replacement(name):
    config = {}
    configure_runtime(config, "vllm", {"endpoint": MODEL, "api_key_env": KEY, "model": "test"})
    before = deepcopy(config)
    with pytest.raises(ValueError, match="credential"):
        configure_runtime(config, "vllm", {"endpoint": OTHER, **name})
    assert config == before
    assert configure_runtime(config, "vllm", {"endpoint": MODEL + "/v1/"})["api_key_env"] == KEY
    changed = configure_runtime(config, "vllm", {"endpoint": OTHER, "api_key_env": ""})
    assert not changed["api_key_env"]
    with pytest.raises(ValueError, match="credential"):
        configure_runtime(config, "vllm", {"endpoint": MODEL, "api_key_env": KEY})
    assert configure_runtime(config, "vllm", {"api_key_env": KEY})["endpoint"] == OTHER


@pytest.mark.asyncio
@pytest.mark.parametrize("action,step", [("edit", 1), ("remove", 2), ("revoke", 3), ("edit", 6)])
async def test_stale_probes_stop_and_cannot_publish_after_change(tmp_path, monkeypatch, action, step):
    nodes = RemoteNodeManager(str(tmp_path))
    node = nodes.save(NODE)
    received = []
    monkeypatch.setenv(KEY, "fixture-only")

    def handle(request):
        assert request.headers.get("authorization") == "Bearer fixture-only"
        received.append(request.url.path)
        if len(received) == step:
            if action == "edit":
                nodes.save({"id": node["id"], "base_url": OTHER, "api_key_env": ""})
                nodes.probes[node["id"]] = {"ready": True, "models": ["fresh"]}
            elif action == "remove":
                nodes.remove(node["id"])
            else:
                monkeypatch.delenv(KEY)
        return httpx.Response(200, json={"data": [{"id": "stale-data"}]})

    client = httpx.AsyncClient
    monkeypatch.setattr(httpx, "AsyncClient", lambda **kw: client(**kw, transport=httpx.MockTransport(handle)))
    reply = await nodes.probe(node["id"])
    assert len(received) == step and not reply["ready"]
    assert "stale-data" not in json.dumps([reply, nodes.list()])
    if action == "edit":
        assert nodes.probes[node["id"]]["models"] == ["fresh"]
    else:
        assert node["id"] not in nodes.probes


@pytest.mark.asyncio
async def test_disabled_node_cannot_probe_or_acquire_new_work(tmp_path, monkeypatch):
    nodes = RemoteNodeManager(str(tmp_path))
    node = nodes.save({**NODE, "enabled": False})
    monkeypatch.setattr(httpx, "AsyncClient", lambda **kw: pytest.fail("opened disabled transport"))
    manager = RuntimeRecipeManager(str(tmp_path), None, nodes, None)
    assert not (await nodes.probe(node["id"]))["ready"]
    with pytest.raises(ValueError, match="disabled"):
        await nodes.launch(node["id"], "recipe")
    with pytest.raises(ValueError, match="disabled"):
        manager._check_launch_environment({"node_id": node["id"]})
    assert nodes.remove(node["id"])


def launch_fixture(tmp_path):
    from llm_router import LLMRouter

    row = {"endpoint": OTHER + "/v1/", "model": "previous", "api_key_env": "PREVIOUS_FIXTURE",
           "context_size": 16384, "unrecognized": "preserve"}
    router = LLMRouter({"mode": "local", "inference": {"runtimes": {"vllm": row}}},
                       str(tmp_path), data_dir=str(tmp_path))
    manager = RuntimeRecipeManager(str(tmp_path), None, None, None)
    manager.bind_host(SimpleNamespace(router=router))
    manager._owned_remote_node = {**NODE, "id": "reviewed"}
    recipe = {"node_id": "reviewed", "runtime_id": "vllm", "endpoint": MODEL, "model": "new",
              "api_key_env": KEY}
    return manager, router, recipe


@pytest.mark.asyncio
@pytest.mark.parametrize("field", ["node_id", "endpoint", "api_key_env"])
async def test_recipe_requires_the_acknowledged_node_and_credential(tmp_path, monkeypatch, field):
    manager, router, recipe = launch_fixture(tmp_path)
    before = deepcopy(router.cfg)
    monkeypatch.setattr(httpx, "AsyncClient", lambda **kw: pytest.fail("unreviewed transport"))
    recipe[field] = "wrong" if field != "endpoint" else OTHER
    with pytest.raises(ValueError, match="node"):
        await manager._attach_recipe(recipe)
    assert router.cfg == before


@pytest.mark.asyncio
@pytest.mark.parametrize("outcome", [
    "failure", "cancel", "cancel_pending", "changed", "selection", "revoked", "confirmed",
])
async def test_recipe_only_publishes_a_confirmed_choice_for_the_original_selection(
        tmp_path, monkeypatch, outcome):
    manager, router, recipe = launch_fixture(tmp_path)
    previous = router.engine
    expected = deepcopy(router.cfg)
    writes = []
    monkeypatch.setattr(router, "save_config", lambda **kw: writes.append(deepcopy(router.cfg)) or True)
    monkeypatch.setattr(httpx, "AsyncClient", lambda **kw: pytest.fail("unexpected transport"))

    async def probe(candidate):
        assert candidate.endpoint == MODEL and candidate.api_key_env == KEY
        assert router.cfg == expected and not writes
        if outcome == "failure":
            raise RuntimeError("synthetic rejection")
        if outcome == "cancel":
            raise asyncio.CancelledError()
        if outcome == "cancel_pending":
            asyncio.current_task().cancel()
            try:
                await asyncio.sleep(0)
            except asyncio.CancelledError:
                pass
        if outcome == "selection":
            for config in (expected, router.cfg):
                config["inference"]["runtime"] = "mlx"
        if outcome == "changed":
            for config in (expected, router.cfg):
                config["inference"]["runtimes"]["vllm"]["api_key_env"] = "NEW_SELECTION"
        if outcome == "revoked":
            manager._owned_remote_node = None
        candidate.ready = True

    from model_runtime.external_runtime import ExternalOpenAIRuntime
    monkeypatch.setattr(ExternalOpenAIRuntime, "start", probe)
    if outcome == "confirmed":
        await manager._attach_recipe(recipe)
        assert router.engine.ready and router.engine.model == "new"
        assert runtime_config(router.cfg, "vllm")["api_key_env"] == KEY
        assert runtime_config(router.cfg, "vllm")["endpoint"] == MODEL
        assert writes == [router.cfg]
    else:
        with pytest.raises(asyncio.CancelledError if outcome.startswith("cancel") else RuntimeError):
            await asyncio.create_task(manager._attach_recipe(recipe))
        assert router.cfg == expected and router.engine is previous and not writes

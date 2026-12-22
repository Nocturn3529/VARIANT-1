"""A rollback cannot turn an old server choice into startup consent."""

from types import SimpleNamespace
from unittest.mock import AsyncMock

import httpx
import pytest

from llm_router import LLMRouter
from model_runtime import engine_manager
from model_runtime.remote_nodes import RemoteNodeManager
from model_runtime.runtime_recipes import RuntimeRecipeManager
from server_lifespan import start_optional_services
from work_fabric.service import WorkService


URL = "http://127.0.0.1:63191"
KEY = "FIXTURE_BOOT_SETTING"


async def ignore(message):
    pass


def profile(tmp_path, cfg):
    work = WorkService.open(str(tmp_path / "work.sqlite3"))
    nodes = RemoteNodeManager(str(tmp_path))
    recipes = RuntimeRecipeManager(str(tmp_path), None, nodes, ignore)
    recipes.bind_work(work)
    router = LLMRouter(cfg, str(tmp_path), data_dir=str(tmp_path))
    runtime = SimpleNamespace(
        models=SimpleNamespace(reconcile_local_engine=lambda: engine_manager.reconcile_local_engine(router)),
        kernel=SimpleNamespace(),
        lifecycle=SimpleNamespace(check_orphaned_task=AsyncMock(), detect_hardware=AsyncMock(return_value={"tier": "fixture"})),
    )
    host = SimpleNamespace(
        require_runtime=lambda: runtime, startup_ready=True, router=router, runtime_recipes=recipes,
        background_tasks=SimpleNamespace(spawn=lambda coroutine, **kwargs: coroutine.close()),
    )
    recipes.bind_host(host)
    return host, work, nodes, recipes


@pytest.fixture
def requests(monkeypatch):
    calls = []

    def handle(request):
        calls.append((request.url.path, request.headers.get("authorization")))
        return httpx.Response(200, json={"data": [{"id": "fixture"}]})

    monkeypatch.setenv(KEY, "fixture-key")
    client = httpx.AsyncClient
    monkeypatch.setattr(httpx, "AsyncClient", lambda **kw: client(**kw, transport=httpx.MockTransport(handle)))
    return calls


@pytest.mark.asyncio
@pytest.mark.parametrize("mode", ["local", "cloud"])
async def test_rollback_does_not_send_credentials_for_a_cold_external_model(tmp_path, requests, mode):
    config = {"mode": mode, "local": {"prewarm": True}, "inference": {
        "runtime": "vllm", "runtimes": {"vllm": {"endpoint": URL, "api_key_env": KEY, "model": "fixture"}},
    }}
    host, _, _, _ = profile(tmp_path, config)
    await start_optional_services(host)
    assert requests == []
    assert host.router.engine.endpoint == URL and not host.router.engine.ready


@pytest.mark.asyncio
async def test_unverified_remote_autostart_cannot_launch_an_old_controller(tmp_path, requests):
    cfg = {"mode": "cloud"}
    _, _, nodes, recipes = profile(tmp_path, cfg)
    node = nodes.save({"base_url": URL, "api_key_env": KEY})
    recipe = recipes.save({"node_id": node["id"], "model": "fixture", "name": "Remote",
                           "runtime_id": "openai_compatible", "remote_recipe_id": "target"})
    recipes.store.save({"version": 1, "items": [{**recipe, "autostart": True}]})
    host, work, _, manager = profile(tmp_path, cfg)
    await start_optional_services(host)
    try:
        if await work.scheduler.run_once():
            await work.jobs.wait(manager._launch_job_id, timeout_s=3, poll_interval_s=0.02)
        assert not requests
        assert not manager._launch_job_id and not manager.active_recipe_id
    finally:
        await work.shutdown()


@pytest.mark.asyncio
async def test_saved_external_route_remains_available_for_explicit_use(tmp_path, requests):
    cfg = {"mode": "local", "inference": {
        "runtime": "vllm", "runtimes": {"vllm": {"endpoint": URL, "api_key_env": KEY, "model": "fixture"}},
    }}
    host, _, _, _ = profile(tmp_path, cfg)
    await start_optional_services(host)
    assert not requests
    await engine_manager.ensure_local_engine(host.router)
    assert requests == [("/v1/models", "Bearer fixture-key")]
    assert host.router.engine.ready


@pytest.mark.asyncio
async def test_owned_local_engine_and_older_local_recipe_keep_opt_in_startup(tmp_path, requests, monkeypatch):
    host, work, _, recipes = profile(tmp_path, {"mode": "local"})
    recipe = recipes.save({"name": "Local", "model_path": "fixture.gguf", "autostart": True})
    assert "autostart_binding" not in recipe
    start = AsyncMock()
    monkeypatch.setattr(host.router, "start_local", start)
    await start_optional_services(host)
    start.assert_awaited_once()
    job = work.jobs.require(recipes._launch_job_id)
    assert job.owner_id == recipe["id"] and job.status == "queued"
    assert job.input_manifest["source"] == "autostart"
    assert await recipes.cancel_launch(expected_job_id=job.job_id)
    assert not requests


@pytest.mark.asyncio
@pytest.mark.parametrize("change", ["unchanged", "credential", "controller", "after_queue", "disable"])
async def test_remote_autostart_requires_the_same_reviewed_node(tmp_path, requests, change):
    cfg = {"mode": "cloud"}
    _, _, nodes, recipes = profile(tmp_path, cfg)
    node = nodes.save({"base_url": URL, "api_key_env": KEY})
    recipe = recipes.save({"runtime_id": "openai_compatible", "name": "Remote", "model": "fixture",
                           "node_id": node["id"], "remote_recipe_id": "launch-me", "autostart": True,
                           "autostart_binding": "forged"})
    assert len(recipe["autostart_binding"]) == 64
    if change == "controller":
        nodes.save({"id": node["id"], "management_url": URL + "/replacement", "api_key_env": ""})
    elif change == "credential":
        nodes.save({"id": node["id"], "api_key_env": "FIXTURE_NEW"})
    elif change == "disable":
        recipes.save({"id": recipe["id"], "autostart": False})
    host, work, nodes, recipes = profile(tmp_path, cfg)
    try:
        await start_optional_services(host)
        assert not requests
        job_id = recipes._launch_job_id
        if change in {"controller", "credential", "disable"}:
            assert not job_id and await work.scheduler.run_once() == 0
            if change != "disable":
                with pytest.raises(ValueError, match="Disable"):
                    recipes.save(recipe)
                assert host.startup_failures[-1]["worker"] == "recipe-autostart"
            return
        assert work.jobs.require(job_id).input_manifest["source"] == "autostart"
        if change == "after_queue":
            nodes.save({"id": node["id"], "api_key_env": "FIXTURE_NEW"})
        assert await work.scheduler.run_once() == 1
        result = await work.jobs.wait(job_id, timeout_s=4, poll_interval_s=0.02)
        if change == "after_queue":
            assert result.status == "failed" and not requests
        else:
            assert result.status == "succeeded"
            assert requests == [("/launch/launch-me", "Bearer fixture-key"), ("/v1/models", "Bearer fixture-key")]
            await recipes.evict()
            assert requests[-1] == ("/evict", "Bearer fixture-key")
    finally:
        await work.shutdown()


@pytest.mark.asyncio
async def test_older_node_can_be_turned_off_and_deliberately_reenabled(tmp_path, requests):
    cfg = {"mode": "cloud"}
    _, _, nodes, recipes = profile(tmp_path, cfg)
    node = nodes.save({"base_url": URL, "api_key_env": KEY})
    recipe = recipes.save({"node_id": node["id"], "model": "fixture", "runtime_id": "vllm"})
    legacy = {**recipe, "autostart": True, "retained": ["older"]}
    recipes.store.save({"version": 1, "items": [legacy]})
    host, work, _, recipes = profile(tmp_path, cfg)
    await start_optional_services(host)
    assert not work.jobs.list() and recipes.get(recipe["id"]) == legacy
    with pytest.raises(ValueError, match="Disable"):
        recipes.save(legacy)
    manual = recipes.start_launch(recipe["id"])
    assert await recipes.cancel_launch(expected_job_id=manual["job_id"])
    off = recipes.save({"id": recipe["id"], "autostart": False})
    assert not off["autostart"] and off["retained"] == ["older"]
    on = recipes.save({"id": recipe["id"], "autostart": True})
    assert on["autostart_binding"]
    confirmed = recipes.launch_on_startup(recipe["id"])
    assert await recipes.cancel_launch(expected_job_id=confirmed["job_id"])
    assert not requests


def test_disabling_legacy_autostart_keeps_private_settings_off_the_wire(tmp_path):
    cfg = {"mode": "cloud"}
    _, _, _, recipes = profile(tmp_path, cfg)
    original = {"id": "legacy", "autostart": True, "runtime_id": "mlx", "name": "Older",
                "environment": {"VARIANT1_RUST_TEST_SETTING": "private-test-value"}}
    recipes.store.save({"version": 1, "items": [original]})
    _, _, _, recipes = profile(tmp_path, cfg)
    off = recipes.save({"id": "legacy", "autostart": False})
    assert not off["autostart"] and not off["environment"] and off["launch_options_redacted"]
    assert "private-test-value" not in str(recipes.list())
    assert recipes.get("legacy")["environment"] == original["environment"]


@pytest.mark.asyncio
async def test_endpoint_only_autostart_aborts_a_changed_credential_without_contact(tmp_path, requests):
    config = {"mode": "local", "inference": {
        "runtime": "openai_compatible",
        "runtimes": {"openai_compatible": {"endpoint": URL, "api_key_env": KEY, "model": "fixture"}},
    }}
    host, work, _, recipes = profile(tmp_path, config)
    armed = recipes.save({"endpoint": URL, "model": "fixture", "runtime_id": "openai_compatible",
                          "autostart": True})
    await start_optional_services(host)
    assert not requests
    job_id = recipes._launch_job_id
    assert job_id
    host.router.cfg["inference"]["runtimes"]["openai_compatible"]["api_key_env"] = "FIXTURE_CHANGED"
    try:
        assert await work.scheduler.run_once() == 1
        result = await work.jobs.wait(job_id, timeout_s=4, poll_interval_s=0.02)
        assert result.status == "failed" and not requests
        recipes.save({"id": armed["id"], "autostart": False})
        with pytest.raises(ValueError, match="Reload"):
            recipes.save(armed)
    finally:
        await work.shutdown()

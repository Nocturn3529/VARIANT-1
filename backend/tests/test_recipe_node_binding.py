"""A queued Python recipe must not follow a changed controller."""

import asyncio
from dataclasses import replace
import json
from types import SimpleNamespace

import httpx
import pytest

from model_runtime.remote_nodes import RemoteNodeManager
from model_runtime.runtime_recipes import RuntimeRecipeManager
from work_fabric.service import WorkService


FIRST = "http://127.0.0.1:63501"
SECOND = "http://127.0.0.1:63502"
KEY = "FIXTURE_FIRST_NODE"
OTHER = "FIXTURE_SECOND_NODE"


async def ignore(_):
    pass


def stack(root):
    work = WorkService.open(str(root / "work.sqlite3"))
    nodes = RemoteNodeManager(str(root))
    recipes = RuntimeRecipeManager(str(root), None, nodes, ignore)
    recipes.bind_work(work)
    return work, nodes, recipes


def submit(root):
    work, nodes, recipes = stack(root)
    node = nodes.save({"base_url": FIRST, "api_key_env": KEY})
    recipe = recipes.save({"name": "reviewed", "runtime_id": "openai_compatible", "model": "fixture",
                           "node_id": node["id"], "remote_recipe_id": "requested"})
    receipt = recipes.start_launch(recipe["id"])
    return work, nodes, recipes, node, recipe, work.jobs.require(receipt["job_id"])


@pytest.fixture
def transport(monkeypatch):
    calls = []

    def record(request):
        calls.append((str(request.url), request.headers.get("authorization")))
        return httpx.Response(400, text="rejected by synthetic controller")

    monkeypatch.setenv(KEY, "first-dummy")
    monkeypatch.setenv(OTHER, "second-dummy")
    client = httpx.AsyncClient
    monkeypatch.setattr(httpx, "AsyncClient", lambda **kw: client(**kw, transport=httpx.MockTransport(record)))
    return calls


@pytest.mark.asyncio
@pytest.mark.parametrize("change", ["base_url", "management_url", "credential", "remove", "recipe"])
async def test_remote_queued_request_cannot_follow_replacement(tmp_path, transport, change, monkeypatch):
    _, nodes, recipes, node, recipe, job = submit(tmp_path)
    if change == "credential":
        nodes.save({"id": node["id"], "api_key_env": OTHER})
    elif change == "remove":
        nodes.remove(node["id"])
    elif change == "recipe":
        recipes.save({**recipe, "remote_recipe_id": "replacement"})
    else:
        nodes.save({"id": node["id"], change: SECOND, "api_key_env": ""})
        nodes.save({"id": node["id"], "api_key_env": OTHER})
    evictions = []

    async def evict(**kw):
        evictions.append(kw)

    monkeypatch.setattr(recipes, "_evict_unlocked", evict)
    with pytest.raises((RuntimeError, ValueError)):
        await recipes._work_launch(SimpleNamespace(
            job=job, progress=lambda _: None, cancellation_requested=lambda: False,
        ))
    assert not transport
    assert not evictions
    assert not recipes.launching_recipe_id and not recipes._launch_job_id


@pytest.mark.asyncio
@pytest.mark.parametrize("outcome", ["confirmed", "replaced", "changed_after_ack", "transport_lost"])
async def test_scheduler_reopens_only_the_exact_node_and_never_replays_a_post(
        tmp_path, monkeypatch, outcome):
    from llm_router import LLMRouter

    _, _, _, node, recipe, queued = submit(tmp_path)
    assert queued.max_attempts == 1 and queued.retry_policy["on_lease_expiry"] == "unknown_effect"
    assert KEY not in json.dumps(queued.input_manifest)
    work, nodes, recipes = stack(tmp_path)
    calls = []
    monkeypatch.setenv(KEY, "fixture-only")
    router = LLMRouter({"mode": "local"}, str(tmp_path), data_dir=str(tmp_path))
    recipes.bind_host(SimpleNamespace(router=router))

    def replace_node():
        nodes.save({"id": node["id"], "management_url": SECOND, "api_key_env": ""})

    def handle(request):
        assert request.headers.get("authorization") == "Bearer fixture-only"
        assert str(request.url).startswith(FIRST + "/")
        calls.append(request.url.path)
        if request.url.path == "/launch/requested":
            if outcome == "transport_lost":
                raise httpx.ReadError("synthetic interruption", request=request)
            if outcome == "changed_after_ack":
                replace_node()
        return httpx.Response(200, json={"data": [{"id": "fixture"}]})

    if outcome == "replaced":
        replace_node()
    client = httpx.AsyncClient
    monkeypatch.setattr(httpx, "AsyncClient", lambda **kw: client(**kw, transport=httpx.MockTransport(handle)))
    try:
        assert await work.scheduler.run_once() == 1
        result = await work.jobs.wait(queued.job_id, timeout_s=4, poll_interval_s=0.02)
        assert await work.scheduler.run_once() == 0
        if outcome == "confirmed":
            assert result.status == "succeeded" and result.attempt == 1
            assert recipes.active_recipe_id == recipe["id"]
            assert router.engine.api_key_env == KEY and router.engine.ready
            assert calls == ["/launch/requested", "/v1/models", "/v1/models"]
            await recipes.evict()
            assert calls[-1] == "/evict"
        elif outcome == "transport_lost":
            assert result.status == "unknown_effect" and result.attempt == 1
            assert calls == ["/launch/requested"]
        else:
            assert result.status == "failed" and not recipes.active_recipe_id
            assert calls == ([] if outcome == "replaced" else ["/launch/requested", "/evict"])
        assert "fixture-only" not in str(result)
    finally:
        await work.shutdown()
    reopened, _, _ = stack(tmp_path)
    try:
        assert await reopened.scheduler.run_once() == 0
        assert reopened.jobs.require(queued.job_id).status == result.status
    finally:
        await reopened.shutdown()


@pytest.mark.asyncio
async def test_incomplete_or_previously_attempted_remote_job_never_dispatches(tmp_path, transport):
    from work_fabric.jobs import UnknownJobEffect

    _, _, recipes, _, recipe, job = submit(tmp_path)
    legacy = {"recipe": recipe, "source": "user"}
    for stale, error in [
        (replace(job, input_manifest=legacy), RuntimeError),
        (replace(job, input_manifest={**job.input_manifest, "binding": "a" * 64}), RuntimeError),
        (replace(job, attempt=2), UnknownJobEffect),
        (replace(job, input_manifest={**job.input_manifest, "source": "crash_restart"}), RuntimeError),
    ]:
        with pytest.raises(error):
            await recipes._work_launch(SimpleNamespace(
                job=stale, progress=lambda _: None, cancellation_requested=lambda: False,
            ))
        assert not transport


@pytest.mark.asyncio
@pytest.mark.parametrize("change", ["cancel", "node"])
async def test_preempted_after_retirement_does_not_send_to_the_controller(tmp_path, transport, monkeypatch, change):
    _, nodes, recipes, node, _, job = submit(tmp_path)
    cancelled = False

    async def retire(**kw):
        nonlocal cancelled
        if change == "cancel":
            cancelled = True
        else:
            nodes.save({"id": node["id"], "api_key_env": OTHER})

    monkeypatch.setattr(recipes, "_evict_unlocked", retire)
    with pytest.raises(asyncio.CancelledError if change == "cancel" else RuntimeError):
        await recipes._work_launch(SimpleNamespace(
            job=job, progress=lambda _: None, cancellation_requested=lambda: cancelled,
        ))
    assert not transport


def test_running_remote_lease_expiry_never_requeues_a_controller_request(tmp_path):
    work, _, _, _, _, job = submit(tmp_path)
    repository = work.jobs.repository
    lease = repository.lease_next_job("worker", lease_ttl_s=15)
    assert lease.job_id == job.job_id
    running = repository.start_job(job.job_id, lease_owner="worker", lease_epoch=lease.lease_epoch)
    expired = running.lease_expires_at + 1
    recovered, = repository.recover_expired_job_leases(now=expired)
    assert recovered.status == "unknown_effect"
    assert repository.lease_next_job("different-worker", now=expired + 60) is None

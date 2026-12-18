"""Queued standalone launches are confined to the reviewed runtime and recipe."""

import asyncio
from dataclasses import replace
import json
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from model_runtime import runtime_recipes
from model_runtime.external_runtime import ExternalOpenAIRuntime
from work_fabric.jobs import UnknownJobEffect
from tests.test_inference_autostart_scope import KEY, URL, profile, requests


RUNTIME = "openai_compatible"
OTHER = "FIXTURE_STANDALONE_OTHER"


def queue(root):
    config = {"mode": "local", "inference": {
        "runtime": RUNTIME,
        "runtimes": {RUNTIME: {"endpoint": URL, "model": "fixture", "api_key_env": KEY}},
    }}
    host, work, _, recipes = profile(root, config)
    recipe = recipes.save({"runtime_id": RUNTIME, "model": "fixture", "endpoint": URL})
    row = recipes.start_launch(recipe["id"])
    job = work.jobs.require(row["job_id"])
    return host, work, recipes, recipe, job


@pytest.mark.asyncio
@pytest.mark.parametrize("change", ["key", "recipe", "key_eviction", "recipe_eviction", "route", "unchanged"])
async def test_standalone_job_uses_only_its_reviewed_destination(tmp_path, requests, change, monkeypatch):
    monkeypatch.setenv(OTHER, "synthetic-second")
    host, work, recipes, recipe, job = queue(tmp_path)
    evictions = []
    evict = recipes._evict_unlocked

    def update():
        if change.startswith("key"):
            host.router.cfg["inference"]["runtimes"][RUNTIME]["api_key_env"] = OTHER
        elif change.startswith("recipe"):
            recipes.save({**recipe, "endpoint": URL + "/changed"})
        elif change == "route":
            host.router.cfg["mode"] = "cloud"

    async def evict_checked(*, clear_adapter):
        await evict(clear_adapter=clear_adapter)
        if not clear_adapter:
            evictions.append(True)
            if change.endswith("_eviction"):
                update()

    monkeypatch.setattr(recipes, "_evict_unlocked", evict_checked)
    try:
        if not change.endswith("_eviction"):
            update()
        assert "fixture-key" not in json.dumps(job.input_manifest)
        assert not requests
        assert await work.scheduler.run_once() == 1
        result = await work.jobs.wait(job.job_id, timeout_s=4, poll_interval_s=0.02)
        if change == "unchanged":
            assert requests == [("/v1/models", "Bearer fixture-key")]
            assert result.status == "succeeded"
        else:
            assert requests == []
            assert result.status == "failed"
            assert evictions == ([True] if change.endswith("_eviction") else [])
    finally:
        await work.shutdown()


@pytest.mark.asyncio
async def test_queued_standalone_rejects_legacy_jobs_and_expired_leases(tmp_path, requests):
    _, work, recipes, recipe, job = queue(tmp_path)
    older = {"recipe": recipe, "source": "user"}
    try:
        for job_to_run, reason in [
            (replace(job, input_manifest=older, max_attempts=3), RuntimeError),
            (replace(job, input_manifest={**job.input_manifest, "source": "autostart"}), RuntimeError),
            (replace(job, attempt=2), UnknownJobEffect),
        ]:
            with pytest.raises(reason):
                await recipes._work_launch(SimpleNamespace(
                    job=job_to_run, progress=lambda _: None, cancellation_requested=lambda: False,
                ))
            assert not requests and not recipes.active_recipe_id
        assert job.max_attempts == 1 and job.retry_policy["on_lease_expiry"] == "unknown_effect"
    finally:
        await work.shutdown()


@pytest.mark.asyncio
@pytest.mark.parametrize("change", ["key", "recipe", "during_delay", "unchanged"])
@pytest.mark.parametrize("poll", [True, False])
async def test_crash_restart_cannot_rebind_an_active_standalone_runtime(tmp_path, requests, monkeypatch, change, poll):
    config = {"mode": "local", "inference": {
        "runtime": "vllm",
        "runtimes": {"vllm": {"endpoint": URL, "model": "fixture", "api_key_env": KEY}},
    }}
    host, work, _, recipes = profile(tmp_path, config)
    recipe = recipes.save({"runtime_id": "vllm", "model": "fixture", "endpoint": URL})
    exited = asyncio.Event()

    async def wait():
        await exited.wait()
        return 7

    process = SimpleNamespace(pid=None, stdout=None, returncode=None, wait=wait)
    spawn = AsyncMock(return_value=process)
    monkeypatch.setattr(recipes, "_resolve_target", lambda _: {})
    monkeypatch.setattr(recipes, "_command", lambda *_: (["inert-fixture"], {}))
    monkeypatch.setattr(asyncio, "create_subprocess_exec", spawn)
    monkeypatch.setattr(runtime_recipes, "attach_process_and_reap", AsyncMock(return_value=None))
    monkeypatch.setattr(recipes, "_wait_ready", AsyncMock(return_value=True))
    monkeypatch.setattr(recipes, "_read_logs", AsyncMock(return_value=None))
    try:
        job_id = recipes.start_launch(recipe["id"])["job_id"]
        assert await work.scheduler.run_once() == 1
        initial = await work.jobs.wait(job_id, timeout_s=4, poll_interval_s=0.02)
        assert initial.status == "succeeded" and spawn.await_count == 1
        assert requests == [("/v1/models", "Bearer fixture-key")]
        if change == "key":
            host.router.cfg["inference"]["runtimes"]["vllm"]["api_key_env"] = OTHER
        elif change == "recipe":
            recipes.save({**recipe, "endpoint": URL + "/new"})
        process.returncode = 7
        if poll:
            recipes.process_status()
        exited.set()
        await asyncio.wait_for(recipes._watcher_task, timeout=3)
        pending = recipes._pending_launch()
        if change in {"key", "recipe"}:
            assert not pending
        else:
            assert pending and pending.input_manifest["source"] == "crash_restart"
            if change == "during_delay":
                recipes.save({**recipe, "model": "mutated"})
                with pytest.raises(RuntimeError):
                    await recipes._work_launch(SimpleNamespace(
                        job=pending, progress=lambda _: None, cancellation_requested=lambda: False,
                    ))
            assert await recipes.cancel_launch(expected_job_id=pending.job_id)
        assert spawn.await_count == 1 and len(requests) == 1
    finally:
        process.returncode = 7
        exited.set()
        await recipes.shutdown()
        await work.shutdown()


@pytest.mark.asyncio
@pytest.mark.parametrize("change", ["unchanged", "new_key", "removed", "retargeted"])
async def test_reopened_standalone_job_revalidates_before_contact(tmp_path, requests, monkeypatch, change):
    host, work, _, recipe, job = queue(tmp_path)
    assert KEY not in json.dumps(job.input_manifest)
    settings = json.loads(json.dumps(host.router.cfg))
    await work.shutdown()
    if change == "new_key":
        monkeypatch.setenv(OTHER, "synthetic-after-restart")
        settings["inference"]["runtimes"][RUNTIME]["api_key_env"] = OTHER
    elif change == "retargeted":
        settings["inference"]["runtimes"][RUNTIME]["endpoint"] = URL + "/other"
    if change == "removed":
        recipes = tmp_path / "data/inference/recipes.json"
        saved = json.loads(recipes.read_bytes())
        assert saved["items"] == [recipe]
        recipes.write_text(json.dumps({**saved, "items": []}))
    _, reopened, _, manager = profile(tmp_path, settings)
    try:
        assert not requests
        assert await reopened.scheduler.run_once() == 1
        result = await reopened.jobs.wait(job.job_id, timeout_s=4, poll_interval_s=0.02)
        assert await reopened.scheduler.run_once() == 0
        if change == "unchanged":
            assert result.status == "succeeded" and manager.active_recipe_id == recipe["id"]
            assert requests == [("/v1/models", "Bearer fixture-key")]
        else:
            assert result.status == "failed" and not manager.active_recipe_id and not requests
    finally:
        await reopened.shutdown()


@pytest.mark.asyncio
@pytest.mark.parametrize("change", ["key", "recipe"])
async def test_standalone_ready_response_cannot_commit_a_superseded_choice(tmp_path, requests, monkeypatch, change):
    host, work, recipes, recipe, job = queue(tmp_path)
    original = host.router.engine
    reached, release = asyncio.Event(), asyncio.Event()
    probe = ExternalOpenAIRuntime.probe

    async def delayed(candidate):
        outcome = await probe(candidate)
        reached.set()
        await release.wait()
        return outcome

    monkeypatch.setattr(ExternalOpenAIRuntime, "probe", delayed)
    try:
        assert await work.scheduler.run_once() == 1
        await asyncio.wait_for(reached.wait(), timeout=3)
        settings = host.router.cfg["inference"]["runtimes"][RUNTIME]
        if change == "key":
            settings["api_key_env"] = OTHER
        else:
            recipes.save({**recipe, "endpoint": URL + "/replacement"})
        release.set()
        result = await work.jobs.wait(job.job_id, timeout_s=4, poll_interval_s=0.02)
        assert result.status == "failed" and not recipes.active_recipe_id
        assert host.router.engine is original and not original.ready
        assert settings["api_key_env"] == (OTHER if change == "key" else KEY)
        assert await work.scheduler.run_once() == 0
        assert requests == [("/v1/models", "Bearer fixture-key")]
    finally:
        release.set()
        await work.shutdown()

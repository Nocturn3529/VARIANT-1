from types import SimpleNamespace

import pytest

import ws_inference_platform
from model_runtime.runtime_installer import RuntimeInstaller
from model_runtime.runtime_recipes import RUNTIME_RECIPE_LAUNCH_JOB, RuntimeRecipeManager
from work_fabric.repository import WorkConflict
from work_fabric.scope import WorkScope
from work_fabric.service import WorkService


NATIVE = "inference.runtime.recipe.launch.native.v1"


async def ignore(_message):
    pass


def open_profile(root):
    work = WorkService.open(str(root / "work.sqlite3"))
    installer = RuntimeInstaller(str(root), ignore)
    recipes = RuntimeRecipeManager(str(root), installer, SimpleNamespace(), ignore)
    recipes.bind_work(work)
    return work, recipes


def enqueue(work, recipe_id, *, kind=NATIVE, scope=WorkScope(), owner=None):
    return work.jobs.create(
        kind, owner_kind="inference_recipe", owner_id=owner or recipe_id,
        scope=scope, max_attempts=1,
        input_manifest={
            "schema": "variant1.native.recipe.launch.v1",
            "recipe": {"id": recipe_id}, "digest": "a" * 64, "restart": False, "source": "user",
        },
        idempotency_key="test-queued-launch",
    )


@pytest.mark.asyncio
async def test_python_keeps_native_job_for_its_owner_until_explicit_cancel(tmp_path):
    first, plans = open_profile(tmp_path)
    recipe = plans.save({"name": "Synthetic", "model_path": "model.gguf"})
    key = recipe["id"]
    queued = enqueue(first, key)

    work, recipes = open_profile(tmp_path)
    assert await work.scheduler.run_once() == 0
    assert recipes.list()["launch_job_id"] == queued.job_id
    assert recipes.list()["items"][0]["status"] == "starting"
    with pytest.raises(RuntimeError, match="already in progress"):
        recipes.start_launch(key)
    with pytest.raises(ValueError, match="stop the active"):
        recipes.remove(key)
    recipes._schedule_restart(key)
    assert not work.jobs.list(kind=RUNTIME_RECIPE_LAUNCH_JOB)
    await recipes.shutdown()
    assert work.jobs.require(queued.job_id) == queued

    calls = {}
    messages = []

    def register(kind):
        def bind(action):
            calls[kind] = action
            return action
        return bind

    async def record(message):
        messages.append(message)

    ws_inference_platform.register(register)
    for job_id in ("", "other", queued.job_id):
        await calls["inference:recipe:cancel"](
            SimpleNamespace(runtime_recipes=recipes), SimpleNamespace(send_json=record),
            None, {"job_id": job_id},
        )
        assert messages[-2]["cancelled"] is (job_id == queued.job_id)
        if job_id != queued.job_id:
            assert work.jobs.require(queued.job_id) == queued
    assert work.jobs.require(queued.job_id).status == "cancelled"
    assert recipes.list()["launching_recipe_id"] == ""
    replacement = recipes.start_launch(key)
    assert not await recipes.cancel_launch(expected_job_id=queued.job_id)
    assert await recipes.cancel_launch()
    assert work.jobs.require(replacement["job_id"]).status == "cancelled"
    assert recipes.list()["launch_job_id"] == ""


@pytest.mark.asyncio
@pytest.mark.parametrize("mismatch", [{"scope": WorkScope(chat_id="different")}, {"owner": "other"}])
async def test_cross_scope_jobs_cannot_be_controlled(tmp_path, mismatch):
    work, recipes = open_profile(tmp_path)
    job = enqueue(work, "unowned", **mismatch)
    assert recipes.list()["launch_job_id"] == ""
    assert not await recipes.cancel_launch(expected_job_id=job.job_id)
    assert work.jobs.require(job.job_id) == job


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", [NATIVE, RUNTIME_RECIPE_LAUNCH_JOB])
async def test_incompatible_job_never_reaches_a_launch_or_sets_busy(tmp_path, kind):
    work, recipes = open_profile(tmp_path)
    job = enqueue(work, "fixture", kind=kind)
    with pytest.raises(RuntimeError, match="ownership|manifest"):
        await recipes._work_launch(SimpleNamespace(job=job))
    assert (recipes.launching_recipe_id, recipes._launch_job_id) == ("", "")
    assert not recipes.process


@pytest.mark.asyncio
@pytest.mark.parametrize("runtime", ["llamacpp", "openai_compatible", "vllm"])
async def test_valid_python_launch_resets_state_on_progress_failure_and_success(tmp_path, monkeypatch, runtime):
    work, recipes = open_profile(tmp_path)
    recipe = recipes.save({"runtime_id": runtime, "model": "local-fixture"})
    queued = recipes.start_launch(recipe["id"])
    job = work.jobs.require(queued["job_id"])
    calls = []

    async def launch(request, *, check_node=None):
        if runtime != "llamacpp":
            assert check_node is not None
            check_node()
        calls.append(request)
        return "local-fixture"

    def failed(_):
        raise RuntimeError("lease lost")

    monkeypatch.setattr(recipes, "_launch_owned", launch)
    execution = SimpleNamespace(job=job, progress=failed, cancellation_requested=lambda: False)
    with pytest.raises(RuntimeError, match="lease lost"):
        await recipes._work_launch(execution)
    assert not calls and not recipes.launching_recipe_id and not recipes._launch_job_id
    execution.progress = lambda _: None
    result = await recipes._work_launch(execution)
    assert calls == [recipe] and result.progress["endpoint"] == "local-fixture"
    assert not recipes.launching_recipe_id and not recipes._launch_job_id


def test_concurrent_native_admission_is_checked_in_the_job_transaction(tmp_path, monkeypatch):
    work, recipes = open_profile(tmp_path)
    recipe = recipes.save({"model_path": "isolated.gguf"})
    other, _ = open_profile(tmp_path)
    create = recipes._create_launch_job

    def race(row):
        enqueue(other, "native")
        return create(row)

    monkeypatch.setattr(recipes, "_create_launch_job", race)
    with pytest.raises(WorkConflict, match="already in progress"):
        recipes.start_launch(recipe["id"])
    assert not recipes.launching_recipe_id and not recipes._launch_job_id
    assert not work.jobs.list(kind=RUNTIME_RECIPE_LAUNCH_JOB)
    assert len(work.jobs.list(kind=NATIVE)) == 1

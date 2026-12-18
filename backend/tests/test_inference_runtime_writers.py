"""Concurrent profile writers must not combine unrelated inference settings."""

from concurrent.futures import ThreadPoolExecutor
from copy import deepcopy
from pathlib import Path
from threading import Barrier

import pytest

from llm_router import LLMRouter
from llm_router_config import load_llm_config, save_config
from model_runtime.runtime_catalog import configure_runtime


FIRST = "http://127.0.0.1:63321"
SECOND = "http://127.0.0.1:63322"
KEY = "FIXTURE_RUNTIME_ACCESS"


def profile(tmp_path, *, credential="", selected="llamacpp"):
    path = str(tmp_path / "llm_config.json")
    config = {"mode": "local", "inference": {"runtime": selected}}
    configure_runtime(config, "vllm", {"endpoint": FIRST, "api_key_env": credential, "model": "example"})
    save_config(path, config, strict=True)
    return path, config


def read_bytes(path):
    return Path(path).read_bytes()


@pytest.mark.parametrize("first,second", [
    ({"endpoint": SECOND}, {"api_key_env": KEY}),
    ({"api_key_env": KEY}, {"endpoint": SECOND}),
    ({"endpoint": SECOND}, {"model": "updated"}),
])
def test_concurrent_edits_cannot_create_an_unreviewed_destination(tmp_path, first, second):
    path, baseline = profile(tmp_path)
    old = deepcopy(baseline)
    current, stale = deepcopy(baseline), deepcopy(baseline)
    configure_runtime(current, "vllm", first)
    configure_runtime(stale, "vllm", second)
    assert save_config(path, current, strict=True, baseline=deepcopy(old))
    receipt = read_bytes(path)
    with pytest.raises(RuntimeError, match="inference"):
        save_config(path, stale, strict=True, baseline=baseline)
    assert baseline == old and read_bytes(path) == receipt
    assert not save_config(path, stale, baseline=baseline)
    assert baseline == old and read_bytes(path) == receipt


def test_distinct_runtime_and_preference_edits_survive_both_writers(tmp_path):
    path, baseline = profile(tmp_path)
    first, second = deepcopy(baseline), deepcopy(baseline)
    configure_runtime(first, "vllm", {"api_key_env": KEY})
    configure_runtime(second, "mlx", {"endpoint": SECOND, "model": "local"})
    second["sampling"] = {"top_p": 0.3}
    assert save_config(path, first, baseline=deepcopy(baseline), strict=True)
    assert save_config(path, second, baseline=baseline, strict=True)
    saved = load_llm_config(path)
    assert saved["sampling"] == second["sampling"]
    assert saved["inference"]["runtimes"] == {
        "vllm": first["inference"]["runtimes"]["vllm"],
        "mlx": second["inference"]["runtimes"]["mlx"],
    }


@pytest.mark.parametrize("action", ["credential", "selection", "deleted", "unchanged"])
def test_runtime_commit_rechecks_the_row_even_after_an_unrelated_save(tmp_path, action):
    path, initial = profile(tmp_path)
    router = LLMRouter(deepcopy(initial), str(tmp_path), path, data_dir=str(tmp_path))
    old_engine = router.engine
    current = deepcopy(initial)
    if action == "deleted":
        del current["inference"]["runtimes"]["vllm"]
    else:
        configure_runtime(current, "vllm", {"endpoint": SECOND})
    save_config(path, current, strict=True)
    router.cfg["sampling"] = {"top_p": 0.8}
    assert router.save_config(strict=True)
    old = deepcopy(router.cfg), deepcopy(router._config_baseline), read_bytes(path)
    with pytest.raises(RuntimeError, match="inference"):
        if action == "selection":
            router.commit_inference_runtime("vllm", router.build_inference_runtime("vllm"))
        else:
            router.configure_inference_runtime("vllm", {"api_key_env": "" if action == "unchanged" else KEY})
    assert router.engine is old_engine
    assert (router.cfg, router._config_baseline, read_bytes(path)) == old


@pytest.mark.parametrize("action", ["credential", "selection"])
def test_failed_runtime_save_leaves_live_configuration_unchanged(tmp_path, monkeypatch, action):
    path, baseline = profile(tmp_path)
    router = LLMRouter(deepcopy(baseline), str(tmp_path), path, data_dir=str(tmp_path))
    old_engine = router.engine
    old = deepcopy(router.cfg), deepcopy(router._config_baseline), read_bytes(path)
    monkeypatch.setattr(router, "save_config", lambda **kw: False)
    with pytest.raises(RuntimeError, match="inference"):
        if action == "credential":
            router.configure_inference_runtime("vllm", {"api_key_env": KEY})
        else:
            router.commit_inference_runtime("vllm", router.build_inference_runtime("vllm"))
    assert router.engine is old_engine
    assert (router.cfg, router._config_baseline, read_bytes(path)) == old


@pytest.mark.parametrize("edit", ["ordinary", "runtime"])
def test_a_missing_config_cannot_restore_an_old_credential(tmp_path, edit):
    path, initial = profile(tmp_path, credential=KEY)
    router = LLMRouter(deepcopy(initial), str(tmp_path), path, data_dir=str(tmp_path))
    Path(path).unlink()
    if edit == "ordinary":
        router.cfg["sampling"] = {"top_p": 0.3}
        assert not router.save_config()
    else:
        with pytest.raises(RuntimeError, match="inference"):
            router.configure_inference_runtime("vllm", {"model": "new"})
    assert not Path(path).exists()
    assert router.cfg["inference"] == initial["inference"] == router._config_baseline["inference"]


def test_first_write_preserves_selected_runtime_from_matching_defaults(tmp_path):
    path, initial = profile(tmp_path)
    Path(path).rename(tmp_path / "llm_config.default.json")
    router = LLMRouter(load_llm_config(path), str(tmp_path), path, data_dir=str(tmp_path))
    router.configure_inference_runtime("vllm", {"api_key_env": KEY})
    row = load_llm_config(path)["inference"]["runtimes"]["vllm"]
    assert row == {**initial["inference"]["runtimes"]["vllm"], "api_key_env": KEY}


@pytest.mark.asyncio
@pytest.mark.parametrize("stage", ["before", "probe", "stop"])
async def test_stale_runtime_is_never_published_or_restarted(tmp_path, monkeypatch, stage):
    from model_runtime import engine_manager
    from model_runtime.external_runtime import ExternalOpenAIRuntime

    path, baseline = profile(tmp_path, credential=KEY)
    router = LLMRouter(deepcopy(baseline), str(tmp_path), path, data_dir=str(tmp_path))
    expected = deepcopy(router.cfg)
    replacement = deepcopy(baseline)
    configure_runtime(replacement, "vllm", {"endpoint": SECOND, "api_key_env": ""})
    old = router.engine
    old.ready = True
    events = []

    def replace(at):
        if at == stage:
            save_config(path, replacement, strict=True)

    async def probe(candidate):
        events.append("probe")
        replace("probe")
        candidate.ready = True

    async def stop():
        events.append("stop")
        replace("stop")
        old.ready = False

    monkeypatch.setattr(ExternalOpenAIRuntime, "start", probe)
    monkeypatch.setattr(old, "stop", stop)
    replace("before")
    with pytest.raises(RuntimeError, match="inference"):
        await engine_manager.switch_inference_runtime(router, "vllm")
    assert events == {"before": [], "probe": ["probe"], "stop": ["probe", "stop"]}[stage]
    assert router.cfg == expected and router.engine is old
    assert old.ready == (stage != "stop")
    assert load_llm_config(path) == replacement


def test_simultaneous_route_edits_commit_exactly_one_reviewed_pair(tmp_path):
    path, baseline = profile(tmp_path)
    both = Barrier(2)

    def update(patch):
        proposed = deepcopy(baseline)
        configure_runtime(proposed, "vllm", patch)
        both.wait(timeout=5)
        return save_config(path, proposed, baseline=deepcopy(baseline))

    with ThreadPoolExecutor(max_workers=2) as pool:
        results = list(pool.map(update, ({"endpoint": SECOND}, {"api_key_env": KEY})))
    assert sorted(results) == [False, True]
    row = load_llm_config(path)["inference"]["runtimes"]["vllm"]
    assert (row["endpoint"], row["api_key_env"]) == ((SECOND, "") if results[0] else (FIRST, KEY))


@pytest.mark.asyncio
@pytest.mark.parametrize("outcome", ["approved", "edited", "failed"])
async def test_recipe_publishes_its_runtime_row_and_selection_together(tmp_path, monkeypatch, outcome):
    from types import SimpleNamespace

    from model_runtime.external_runtime import ExternalOpenAIRuntime
    from model_runtime.runtime_recipes import RuntimeRecipeManager

    path, baseline = profile(tmp_path)
    router = LLMRouter(deepcopy(baseline), str(tmp_path), path, data_dir=str(tmp_path))
    original_engine = router.engine
    original_config = deepcopy(router.cfg)
    manager = RuntimeRecipeManager(str(tmp_path), None, None, None)
    manager.bind_host(SimpleNamespace(router=router))
    manager._owned_remote_node = {"id": "owned", "base_url": SECOND, "api_key_env": KEY}
    recipe = {"node_id": "owned", "runtime_id": "vllm", "endpoint": SECOND,
              "api_key_env": KEY, "model": "new"}
    latest = deepcopy(baseline)

    async def probe(candidate):
        assert (candidate.api_key_env, candidate.endpoint) == (KEY, SECOND)
        assert load_llm_config(path) == baseline
        if outcome == "edited":
            configure_runtime(latest, "vllm", {"model": "external-edit"})
            save_config(path, latest, strict=True)
        candidate.ready = True

    monkeypatch.setattr(ExternalOpenAIRuntime, "start", probe)
    if outcome == "approved":
        await manager._attach_recipe(recipe)
        saved = load_llm_config(path)["inference"]
        assert saved == router.cfg["inference"] == router._config_baseline["inference"]
        assert saved["runtime"] == "vllm"
        assert saved["runtimes"]["vllm"]["api_key_env"] == KEY
        assert saved["runtimes"]["vllm"]["endpoint"] == SECOND
    else:
        if outcome == "failed":
            monkeypatch.setattr(router, "save_config", lambda **kw: False)
        with pytest.raises(RuntimeError, match="inference"):
            await manager._attach_recipe(recipe)
        assert router.cfg == original_config and router.engine is original_engine
        assert load_llm_config(path) == latest
        assert router._config_baseline == baseline


@pytest.mark.asyncio
async def test_failed_publication_retires_only_the_uncommitted_candidate(tmp_path, monkeypatch):
    from model_runtime import engine_manager

    path, initial = profile(tmp_path)
    router = LLMRouter(deepcopy(initial), str(tmp_path), path, data_dir=str(tmp_path))
    old = router.engine
    calls = []

    class Candidate:
        runtime_id = "vllm"
        ready = False
        proc = None

        async def start(self):
            calls.append("started")
            self.ready = True

        async def stop(self):
            calls.append("retired")
            self.ready = False

    candidate = Candidate()
    monkeypatch.setattr(router, "build_inference_runtime", lambda *_: candidate)
    monkeypatch.setattr(router, "save_config", lambda **kw: False)
    with pytest.raises(RuntimeError, match="inference"):
        await engine_manager.switch_inference_runtime(router, "vllm")
    assert calls == ["started", "retired"]
    assert not candidate.ready and router.engine is old and load_llm_config(path) == initial

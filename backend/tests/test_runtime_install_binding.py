from contextlib import nullcontext
from copy import deepcopy
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import asyncio
import json
import pytest

import llm_router_config as config
from model_runtime import engine_manager, llama_runtime
from model_runtime.runtime_installer import RuntimeInstaller
from work_fabric.jobs import UnknownJobEffect
from work_fabric.scope import WorkScope


TAG = llama_runtime.DEFAULT_LLAMA_TAG
TARGET = "managed-binary:llamacpp"


@pytest.fixture
def fixture(monkeypatch):
    state = SimpleNamespace()
    cfg = {"local": {"binary": "engine-one", "model": "chosen.gguf", "backend": "cpu"}}
    engine = SimpleNamespace(runtime_id="llamacpp", binary="engine-one", model="chosen.gguf",
                             backend="cpu", proc=SimpleNamespace(pid=18))
    state.router = SimpleNamespace(cfg=cfg, engine=engine, _config_baseline=deepcopy(cfg),
                                   config_path="memory-only")
    state.saved = deepcopy(cfg)
    state.target = dict(id=TARGET, label="Synthetic", runtime_id="llamacpp",
                        manageable=True, tag=TAG, recommended_backend="cpu")
    monkeypatch.setattr(config, "locked_file", lambda path: nullcontext())
    monkeypatch.setattr(config, "load_llm_config", lambda path, **_: deepcopy(state.saved))

    def create(kind, **kwargs):
        state.row = SimpleNamespace(kind=kind, **kwargs, job_id="job", progress={}, status="queued",
                                    attempt=0, created_at=1, started_at=None, completed_at=None, error="")
        return state.row

    state.enqueue = Mock(side_effect=create)
    state.lookup = Mock(side_effect=lambda _: dict(state.target))
    state.stage = Mock(return_value={"tag": TAG, "backend": "cpu", "binary": "staged"})
    state.publish = Mock()
    state.cancel = Mock(return_value=False)
    state.changed = lambda where: None

    async def activate(router, *, check_install=lambda **_: None, mark_activation=None, **receipt):
        state.changed("waiting")
        check_install()
        state.changed("restarting")
        check_install(restarted=True)
        state.publish(**receipt)

    async def thread(task, *args, **kwargs):
        assert task is state.stage
        state.changed("staging")
        return task(*args, **kwargs)

    monkeypatch.setattr(llama_runtime, "install_runtime", state.stage)
    monkeypatch.setattr(engine_manager, "activate_llama_binary", activate)
    monkeypatch.setattr(asyncio, "to_thread", thread)

    def manager():
        driver = RuntimeInstaller("empty", AsyncMock(), router=state.router)
        driver._work = SimpleNamespace(jobs=SimpleNamespace(create=state.enqueue, list=lambda **_: []))
        driver.target = state.lookup
        driver._emit_job = AsyncMock()
        return driver

    def start():
        result = manager().start("llamacpp", operation="update", target_id=TARGET)
        state.lookup.reset_mock()
        state.row.status = "running"
        state.row.attempt = 1
        return result

    async def dispatch():
        return await manager()._work_job(SimpleNamespace(job=state.row, cancellation_requested=state.cancel))

    state.start = start
    state.dispatch = dispatch
    return state


def test_changed_saved_selection_refuses_enqueue(fixture):
    fixture.saved["local"]["binary"] = "other"
    with pytest.raises(RuntimeError, match="Review Local models"):
        fixture.start()
    fixture.enqueue.assert_not_called()


@pytest.mark.asyncio
async def test_reopening_preserves_approved_backend_and_tag(fixture):
    queued = fixture.start()
    fixture.row.progress = {"tag": "b1", "backend": "vulkan"}
    fixture.saved["sampling"] = {"temperature": 0.5}
    fixture.router.cfg["cloud"] = {"provider": "other"}
    result = await fixture.dispatch()
    assert fixture.stage.call_count == 1
    assert fixture.stage.call_args.kwargs.get("tag") == TAG
    assert fixture.stage.call_args.kwargs["backend"] == "cpu"
    fixture.publish.assert_called_once_with(binary="staged", backend="cpu", tag=TAG)
    assert result.progress["status"] == "done"
    for public in (queued, result.progress):
        assert "selection" not in public and "_request" not in public
        assert "engine-one" not in json.dumps(public)
    assert "chosen.gguf" not in json.dumps(fixture.row.input_manifest)


@pytest.mark.parametrize("field", [
    "wrong_job", "owner", "assignment", "scope", "stopped", "other_model", "pid",
    "runtime", "tag", "backend", "operation", "saved", "unbound", "blank", "unsupported",
    "target_changed", "wrong_runtime", "pin_changed", "leased", "cancelled", "retry",
])
@pytest.mark.asyncio
async def test_stale_before_dispatch_never_stages(fixture, field):
    fixture.start()
    record = fixture.row
    plan = record.input_manifest
    router = fixture.router
    changes = {
        "wrong_job": lambda: setattr(record, "kind", "other"),
        "owner": lambda: setattr(record, "owner_kind", "other"),
        "assignment": lambda: setattr(record, "owner_id", "other"),
        "scope": lambda: setattr(record, "scope", WorkScope(chat_id="other")),
        "stopped": lambda: router.cfg["local"].update(binary="new"),
        "other_model": lambda: setattr(router.engine, "model", "new.gguf"),
        "pid": lambda: setattr(router.engine.proc, "pid", 19),
        "runtime": lambda: router.cfg.update(inference={"runtime": "other"}),
        "tag": lambda: plan.update(tag="b1"),
        "backend": lambda: plan.update(backend="vulkan"),
        "operation": lambda: plan.update(operation="repair"),
        "saved": lambda: fixture.saved["local"].update(runtime_tag="b1"),
        "unbound": lambda: plan.pop("selection", None),
        "blank": lambda: plan.update(selection=""),
        "unsupported": lambda: fixture.target.update(manageable=False),
        "target_changed": lambda: fixture.target.update(id="other"),
        "wrong_runtime": lambda: fixture.target.update(runtime_id="mlx"),
        "pin_changed": lambda: fixture.target.update(tag="b1"),
        "leased": lambda: setattr(record, "status", "leased"),
        "cancelled": lambda: setattr(fixture.cancel, "return_value", True),
        "retry": lambda: setattr(record, "attempt", 2),
    }
    changes[field]()
    expected = {"retry": UnknownJobEffect, "cancelled": asyncio.CancelledError}.get(field, RuntimeError)
    with pytest.raises(expected):
        await fixture.dispatch()
    if field not in ("unsupported", "target_changed", "wrong_runtime", "pin_changed"):
        fixture.lookup.assert_not_called()
    fixture.stage.assert_not_called()
    fixture.publish.assert_not_called()


@pytest.mark.parametrize("where", ["staging", "waiting", "restarting"])
@pytest.mark.parametrize("cause", ["config", "cancel", "scope", "backend", "saved", "instance"])
@pytest.mark.asyncio
async def test_recheck_under_lifecycle_lock(fixture, where, cause):
    fixture.start()

    def change(phase):
        if phase == where:
            actions = {
                "config": lambda: fixture.router.cfg["local"].update(model="new.gguf"),
                "cancel": lambda: setattr(fixture.cancel, "return_value", True),
                "scope": lambda: setattr(fixture.row, "scope", WorkScope(goal_id="other")),
                "backend": lambda: fixture.row.input_manifest.update(backend="vulkan"),
                "saved": lambda: fixture.saved["local"].update(binary="elsewhere"),
                "instance": lambda: setattr(fixture.router, "engine", deepcopy(fixture.router.engine)),
            }
            actions[cause]()

    fixture.changed = change
    with pytest.raises(asyncio.CancelledError if cause == "cancel" else RuntimeError):
        await fixture.dispatch()
    assert fixture.stage.call_count == 1
    fixture.publish.assert_not_called()


@pytest.mark.parametrize("changes", [{"tag": "b1"}, {"backend": "vulkan"}, {"binary": ""}])
@pytest.mark.asyncio
async def test_mismatched_receipt_never_activates(fixture, changes):
    fixture.start()
    fixture.stage.return_value.update(changes)
    with pytest.raises(RuntimeError, match="receipt"):
        await fixture.dispatch()
    fixture.publish.assert_not_called()


@pytest.mark.asyncio
async def test_legacy_request_can_stage_only_when_no_router_was_supplied(fixture):
    fixture.start()
    fixture.row.input_manifest.pop("selection", None)
    with pytest.raises(RuntimeError, match="Review Local models"):
        await fixture.dispatch()
    fixture.stage.assert_not_called()
    fixture.router = None
    assert (await fixture.dispatch()).progress["status"] == "done"
    assert fixture.stage.call_count == 1
    fixture.publish.assert_not_called()


def test_disk_changed_at_final_save_preserves_newer_selection(fixture, monkeypatch):
    router = fixture.router
    fixture.saved["local"]["binary"] = "third"
    updates = {"binary": "second", "backend": "cpu", "runtime_tag": TAG}
    write = Mock(side_effect=AssertionError("must not write"))
    monkeypatch.setattr(config.tempfile, "NamedTemporaryFile", write)
    monkeypatch.setattr(config.Path, "mkdir", lambda *_a, **_kw: None)
    monkeypatch.setattr(config.Path, "is_file", lambda *_: True)
    with pytest.raises(RuntimeError, match="Review Local models"):
        config.save_config(router.config_path, router.cfg, strict=True, baseline=router._config_baseline,
                           explicit={"local": updates})
    write.assert_not_called()


@pytest.mark.asyncio
async def test_standalone_unused_lease_without_catalog_tag_keeps_the_builtin_pin(fixture):
    fixture.router = None
    fixture.target.pop("tag")
    fixture.start()
    fixture.row.input_manifest.pop("selection", None)
    fixture.row.input_manifest.pop("tag", None)
    assert (await fixture.dispatch()).progress["status"] == "done"
    assert fixture.stage.call_args.kwargs.get("tag") == TAG
    fixture.publish.assert_not_called()


@pytest.mark.asyncio
async def test_older_job_with_changed_release_cannot_stage_standalone(fixture):
    fixture.router = None
    fixture.start()
    fixture.row.input_manifest.pop("selection", None)
    fixture.row.input_manifest["tag"] = "b1"
    with pytest.raises(RuntimeError):
        await fixture.dispatch()
    fixture.stage.assert_not_called()
    fixture.publish.assert_not_called()

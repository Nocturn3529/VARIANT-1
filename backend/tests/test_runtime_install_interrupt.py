import asyncio
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest

from model_runtime import engine_manager, install_binding, llama_runtime
from model_runtime.install_publication import InstallPublication, NOTICE
from model_runtime.runtime_installer import RUNTIME_INSTALL_JOB, RuntimeInstaller
from work_fabric.scope import WorkScope
from work_fabric.jobs import UnknownJobEffect


@pytest.fixture
def attempt(monkeypatch):
    record = SimpleNamespace(job_id="queued-one", status="running", terminal=False,
                             input_manifest={"runtime_id": "llamacpp", "operation": "install"},
                             started_at=1, created_at=0, completed_at=0, error="", progress={})
    state = SimpleNamespace(cancelling=False, reject_commit=False, changed_owner=False)
    driver = RuntimeInstaller("never-opened", AsyncMock())
    state.driver = driver
    state.job = driver._job_projection(record)
    state.record = record

    def commit(callback):
        if state.reject_commit:
            raise asyncio.CancelledError
        result = callback(None)
        record.status, record.terminal = "succeeded", True
        record.progress = result.progress
        return result

    def finish(job_id, *, status, lease_owner, lease_epoch, progress, error):
        assert job_id == record.job_id and lease_owner == "holder" and lease_epoch == 17
        assert status == "unknown_effect" and not record.terminal
        if state.changed_owner:
            raise RuntimeError("no longer leased")
        record.status, record.terminal = status, True
        record.progress, record.error = progress, error
        return record

    state.commit = Mock(side_effect=commit)
    state.finish = Mock(side_effect=finish)
    state.context = SimpleNamespace(
        job=record, lease_owner="holder", lease_epoch=17,
        service=SimpleNamespace(repository=SimpleNamespace(finish_job=state.finish)),
        commit_result=state.commit, cancellation_requested=lambda: state.cancelling,
        progress=Mock(), request_local_cancellation=Mock(),
    )
    driver._executions[record.job_id] = state.context

    async def fake_thread(function, *args, **kwargs):
        return function(*args, **kwargs)

    monkeypatch.setattr(asyncio, "to_thread", fake_thread)
    return state


@pytest.mark.asyncio
@pytest.mark.parametrize("phase", ["waiting", "occupied", "before_rename"])
async def test_proven_no_publication_still_cancels(attempt, phase):
    async def stage(_, publication):
        attempt.publication = publication
        attempt.cancelling = True
        if phase == "occupied":
            with pytest.raises(FileExistsError):
                with publication.publish():
                    raise FileExistsError
        if phase == "before_rename":
            with publication.publish():
                raise asyncio.CancelledError
        raise asyncio.CancelledError

    attempt.driver._stage_llama = stage
    with pytest.raises(asyncio.CancelledError):
        await attempt.driver._run_job(attempt.job, {})
    assert attempt.job["status"] == "cancelled"
    assert "outcome_unconfirmed" not in attempt.job
    attempt.commit.assert_not_called()
    attempt.finish.assert_not_called()
    with pytest.raises(asyncio.CancelledError):
        with attempt.publication.publish():
            pytest.fail("a late staging callback must not publish")


@pytest.mark.asyncio
@pytest.mark.parametrize("phase", ["published", "restarting", "save_race", "cancelled_worker"])
async def test_late_cancel_retains_one_uncertain_outcome(attempt, phase):
    async def stage(_, publication):
        if phase in ("published", "cancelled_worker"):
            with publication.publish():
                pass
        else:
            publication.mark_activation()
        attempt.cancelling = True
        if phase == "save_race":
            attempt.reject_commit = True
            return
        if phase == "cancelled_worker":
            raise RuntimeError("staging stopped")
        raise asyncio.CancelledError

    attempt.driver._stage_llama = stage
    await attempt.driver._run_job(attempt.job, {})
    assert attempt.record.status == "unknown_effect"
    assert attempt.record.terminal and attempt.record.error == NOTICE
    assert attempt.job["status"] == "error" and attempt.job["outcome_unconfirmed"] is True
    assert attempt.driver._job_projection(attempt.record)["outcome_unconfirmed"] is True
    attempt.finish.assert_called_once()
    assert attempt.commit.call_count == int(phase == "save_race")
    assert attempt.context.progress.call_count == 1
    last = attempt.driver.broadcast.await_args.args[0]
    assert last["outcome_unconfirmed"] is True and last["step"] == NOTICE


@pytest.mark.asyncio
async def test_confirmed_activation_is_already_terminal_before_final_event(attempt):
    async def stage(_, publication):
        publication.mark_activation()

    attempt.driver._stage_llama = stage
    await attempt.driver._run_job(attempt.job, {})
    assert attempt.record.terminal and attempt.record.status == "succeeded"
    assert attempt.record.progress["status"] == "done"
    assert attempt.record.progress["progress"] == 100
    attempt.commit.assert_called_once()
    attempt.finish.assert_not_called()
    assert attempt.context.progress.call_count == 1


@pytest.mark.asyncio
async def test_non_cancelled_failure_after_staging_retains_reason(attempt):
    async def stage(_, publication):
        with publication.publish():
            pass
        raise RuntimeError("the selected engine changed")

    attempt.driver._stage_llama = stage
    with pytest.raises(RuntimeError, match="selected engine changed"):
        await attempt.driver._run_job(attempt.job, {})
    assert attempt.job["status"] == "error"
    assert "outcome_unconfirmed" not in attempt.job
    attempt.commit.assert_not_called()
    attempt.finish.assert_not_called()


@pytest.mark.asyncio
async def test_lost_lease_never_settles_for_the_replacement(attempt):
    async def stage(_, publication):
        publication.mark_activation()
        attempt.changed_owner = True
        raise asyncio.CancelledError

    attempt.driver._stage_llama = stage
    with pytest.raises(UnknownJobEffect):
        await attempt.driver._run_job(attempt.job, {})
    assert not attempt.record.terminal
    attempt.finish.assert_called_once()
    assert attempt.context.progress.call_count == 1
    assert attempt.driver.broadcast.await_args.args[0]["outcome_unconfirmed"] is True


@pytest.mark.asyncio
async def test_cancel_between_slot_check_and_rename_has_no_effect(attempt, monkeypatch):
    publication = InstallPublication()
    rename = Mock()
    monkeypatch.setattr(llama_runtime, "rename", rename)
    monkeypatch.setattr(llama_runtime, "_directory_id", Mock(side_effect=FileNotFoundError))
    monkeypatch.setattr(llama_runtime, "_same_directory", Mock())
    checks = iter((False, True))

    with pytest.raises(llama_runtime.LlamaRuntimeError, match="cancelled"):
        llama_runtime._publish_runtime(
            Path("stage"), None, Path("parent"), None, "cpu", lambda: next(checks),
            publication.publish,
        )
    rename.assert_not_called()
    error = asyncio.CancelledError()
    assert await publication.finish(attempt.context, attempt.job, error) is None
    attempt.finish.assert_not_called()


@pytest.mark.asyncio
@pytest.mark.parametrize("stop", ["after_publish", "at_activation", "after_success"])
async def test_handoff_from_request_to_real_receipt_boundary(attempt, monkeypatch, stop):
    driver = attempt.driver
    driver.router = SimpleNamespace(cfg={}, engine=SimpleNamespace(runtime_id="llamacpp"))
    target = dict(runtime_id="llamacpp", id=install_binding.TARGET, tag=llama_runtime.DEFAULT_LLAMA_TAG,
                  manageable=True, label="Synthetic")
    driver.target = Mock(return_value=target)
    plan = dict(runtime_id="llamacpp", target_id=target["id"], operation="install", backend="cpu")
    install_binding.bind(driver.router, plan, target)
    record = attempt.record
    record.kind, record.attempt = RUNTIME_INSTALL_JOB, 1
    record.owner_kind, record.owner_id = "inference_runtime", target["id"]
    record.scope, record.input_manifest = WorkScope(), plan
    activate = Mock()

    def stage(_, *, publication, tag, backend, **_kwargs):
        assert tag == target["tag"] and backend == plan["backend"]
        if stop != "at_activation":
            with publication():
                pass
        attempt.cancelling = stop == "after_publish"
        return dict(binary="synthetic", tag=tag, backend=backend)

    async def approve(_router, *, check_install, mark_activation, **_receipt):
        check_install()
        mark_activation()
        activate()
        if stop == "at_activation":
            raise asyncio.CancelledError
        check_install(restarted=True)

    monkeypatch.setattr(llama_runtime, "install_runtime", stage)
    monkeypatch.setattr(engine_manager, "activate_llama_binary", approve)
    result = await driver._work_job(attempt.context)
    assert record.terminal
    assert record.progress == result.progress
    assert record.progress["finished_at"] > 0
    assert not driver._executions
    assert activate.call_count == int(stop != "after_publish")
    if stop == "after_success":
        attempt.cancelling = True
        assert record.status == "succeeded"
        attempt.finish.assert_not_called()
    else:
        assert record.status == "unknown_effect"
        attempt.finish.assert_called_once()
        assert result.progress["outcome_unconfirmed"] is True

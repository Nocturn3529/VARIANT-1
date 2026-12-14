import json

import pytest

from model_runtime.llama_runtime_pins import LLAMA_ASSET_PINS, LLAMA_TAG
from model_runtime.runtime_installer import RUNTIME_INSTALL_JOB, RuntimeInstaller
from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_inference import ask
from work_fabric.repository import WorkConflict
from work_fabric.scope import WorkScope
from work_fabric.service import WorkService


NATIVE = "inference.runtime.install.native.v1"
TARGET = "managed-binary:llamacpp"
PLAN = {"runtime_id": "llamacpp", "target_id": TARGET, "operation": "install", "backend": "auto"}
requires_native = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


async def ignore(_):
    pass


def open_profile(root):
    work = WorkService.open(path=str(root / "data/work/work.sqlite3"))
    installer = RuntimeInstaller(str(root), ignore)
    installer.bind_work(work)
    return work, installer


def enqueue(work, kind, *, target=TARGET, chat_id=""):
    return work.jobs.create(
        kind, owner_kind="inference_runtime", owner_id=target, scope=WorkScope(chat_id=chat_id),
        max_attempts=1, input_manifest=dict(PLAN, target_id=target),
    )


@pytest.mark.asyncio
async def test_python_lists_native_job_without_leasing_and_cancels_exact_target(tmp_path):
    work, installer = open_profile(tmp_path)
    job = enqueue(work, NATIVE)
    foreign = enqueue(work, NATIVE, target="elsewhere")
    scoped = enqueue(work, NATIVE, chat_id="elsewhere")
    assert [item["id"] for item in installer.jobs_snapshot()["items"]] == [job.job_id]
    assert work.repository.lease_next_job("python", kinds=[RUNTIME_INSTALL_JOB]) is None
    with pytest.raises(WorkConflict):
        enqueue(work, RUNTIME_INSTALL_JOB)
    assert not await installer.cancel(foreign.job_id)
    assert not await installer.cancel(scoped.job_id)
    assert await installer.cancel(job.job_id)
    assert not await installer.cancel(job.job_id)
    assert work.jobs.require(job.job_id).status == "cancelled"
    assert work.jobs.require(foreign.job_id).status == "queued"


@requires_native
def test_native_install_guard_and_exact_python_job_cancellation(tmp_path):
    work, _ = open_profile(tmp_path)
    pending = enqueue(work, RUNTIME_INSTALL_JOB)
    foreign = enqueue(work, RUNTIME_INSTALL_JOB, target="other")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
            frame(detached, "hello")
            assert ask(detached, "inference:install:cancel", "error", id=pending.job_id)["error"] == "main_deck_required"
        for payload in (PLAN, dict(PLAN, target_id="custom"), dict(PLAN, operation="uninstall"),
                        dict(PLAN, url="file:///invalid"), dict(PLAN, backend="../cpu")):
            assert ask(ws, "inference:install", "error", **payload)["error"] == "inference_operation_unavailable"
        for payload in [{"id": foreign.job_id}, {"id": pending.job_id, "job_id": foreign.job_id}]:
            ask(ws, "inference:install:cancel", "error", **payload)
        assert ask(ws, "inference:install:cancel", "inference:install:cancelled", job_id=pending.job_id)["cancelled"]
    assert work.jobs.require(pending.job_id).status == "cancelled"
    assert work.jobs.require(foreign.job_id).status == "queued"
    assert not (tmp_path / "runtime/llamacpp").exists()


@requires_native
def test_untrusted_cached_install_is_terminal_and_idempotent_across_restart(tmp_path):
    runtime = tmp_path / "runtime/llamacpp"
    downloads = runtime / "downloads"
    downloads.mkdir(parents=True)
    for name in LLAMA_ASSET_PINS:
        (downloads / name).write_bytes(b"invalid isolated archive")
    request = "inference:install"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            local = ask(ws, "inference:platform:get", "inference:platform")["local_runtime"]
            if not local["native_install"]:
                pytest.skip("no managed release for this platform")
            ws.send(json.dumps({"type": request, **PLAN}))
            frame(ws, "error", error="inference_operation_unavailable")
            assert not ask(ws, "inference:install:jobs")["items"]
            job = ask(ws, request, "inference:install:job", **PLAN)
            assert job["tag"] == LLAMA_TAG and job["backend"] == local["recommended_backend"]
            assert job["target_id"] == TARGET
            terminal = frame(ws, "inference:install:job", id=job["id"], status="error")
            assert terminal["error"] and str(tmp_path) not in json.dumps(terminal)
            assert ask(ws, request, "inference:install:job", **PLAN)["id"] == job["id"]
            ask(ws, request, "error", **dict(PLAN, operation="update"))
        host.shutdown()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        assert ask(ws, request, "inference:install:job", **PLAN)["id"] == job["id"]
        snapshot, = ask(ws, "inference:install:jobs")["items"]
        assert snapshot["status"] == "error"
    work, installer = open_profile(tmp_path)
    record = work.jobs.require(job["id"])
    assert record.kind == NATIVE and record.attempt == 1
    assert installer.jobs_snapshot()["items"][0]["id"] == record.job_id
    assert not (runtime / LLAMA_TAG).exists()
    assert all(item.read_bytes() == b"invalid isolated archive" for item in downloads.iterdir())

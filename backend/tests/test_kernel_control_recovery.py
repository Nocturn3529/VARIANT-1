"""Regression tests for generation-scoped work and portable CPython state."""

import asyncio
from types import SimpleNamespace

import pytest
import pytest_asyncio

from kernel_runtime.capabilities import register_kernel_control_job_handlers
from kernel_runtime.capsule_worker import KernelCapsuleWorker
from kernel_runtime.capsules import KERNEL_CHECKPOINT_OUTCOME_SCHEMA
from kernel_runtime.manager import KernelRuntimeManager
from test_kernel_runtime import kernel_stack  # noqa: F401
from work_fabric.capabilities import register_work_fabric_tools
from work_fabric.service import WorkService


CHAT = "control-recovery"


@pytest_asyncio.fixture
async def kernel(kernel_stack):
    manager, _, _ = kernel_stack
    try:
        yield manager
    finally:
        await manager.shutdown()


@pytest_asyncio.fixture
async def work(kernel, tmp_path):
    service = WorkService.open(str(tmp_path / "work.sqlite3"), worker_id="control-test")
    runtime = SimpleNamespace(
        work=service, kernel=kernel, session_artifacts=kernel.artifact_store,
        broker=kernel.broker, registry=kernel.broker.registry,
    )
    host = SimpleNamespace(require_runtime=lambda: runtime, remote_handle_routers={})
    kernel.catalog_service.host = host
    register_work_fabric_tools(host)
    kernel.broker.enabled_resolver = lambda: {tool.name for tool in runtime.registry.all()}
    kernel.catalog_service.enabled_resolver = kernel.broker.enabled_resolver
    kernel.catalog_service.reconcile_registry()
    register_kernel_control_job_handlers(host)
    try:
        yield service
    finally:
        await service.shutdown()


async def _cell(manager, code, label):
    result = await manager.execute(
        chat_id=CHAT, code=code, run_id=f"run-{label}", outer_tool_call_id=f"call-{label}",
    )
    assert result.ok, result.output.text()
    return result


def _enable_recovery(manager):
    manager.registry.ensure_runtime(CHAT, is_new=True)
    manager.configure_continuity(CHAT, checkpoint_enabled=True, restore_on_boot=True)


def _replacement(manager):
    return KernelRuntimeManager(
        registry=manager.registry, broker=manager.broker, artifact_store=manager.artifact_store,
        catalog_service=manager.catalog_service, root=manager.root, instance_id="replacement",
        app_root=manager.app_root, worker_executable=manager.worker_executable,
        limits=manager.limits, capsule_limits=manager.capsule_limits,
        runtime_profile_id=manager.runtime_profile.profile_id, app_version=manager.app_version,
        cell_ledger_path=manager.cell_ledger.path,
    )


@pytest.mark.asyncio
@pytest.mark.parametrize("operation", ["restart", "checkpoint"])
async def test_delayed_public_job_cannot_change_a_replacement_or_recovery_pointer(
    kernel, work, operation,
):
    kernel.registry.ensure_runtime(CHAT, is_new=True)
    code = "first = 42\n"
    if operation == "checkpoint":
        code += "session.configure_continuity(checkpoint_enabled=True, restore_on_boot=True)\n"
    first = await _cell(kernel, code + f"h = session.{operation}()", "enqueue")
    # Hold delivery until the operator has retired the admitting generation.
    leased = work.repository.lease_next_job("control-test")
    assert leased.scope.kernel_generation == first.generation
    closed = await kernel.restart(CHAT)
    assert closed["status"] == "closed"
    if operation == "restart":
        replacement = await _cell(kernel, "later = 99", "replacement")
    else:
        assert closed["checkpoint"]["status"] == "captured"
    receipt = kernel.status(CHAT)["latest_checkpoint"]
    await work.scheduler._execute(leased)
    done = work.jobs.require(leased.job_id)
    assert done.progress["phase"] == done.progress["status"] == "superseded"
    assert done.progress["expected_generation"] == first.generation
    assert kernel.status(CHAT)["latest_checkpoint"] == receipt
    if operation == "restart":
        result = await _cell(kernel, "print(later)", "verify")
        assert result.generation == replacement.generation
        assert result.output.text().strip() == "99"
    else:
        result = await _cell(kernel, "print(first)", "verify")
        assert result.output.text().strip() == "42"
        assert kernel.status(CHAT)["latest_auto_restore"]["status"] == "restored"


@pytest.mark.asyncio
async def test_same_cell_wait_is_deferred_and_checkpoint_completes_once(kernel, work, monkeypatch):
    kernel.registry.ensure_runtime(CHAT, is_new=True)

    async def unexpected_wait(*args, **kwargs):
        pytest.fail("A control job cannot finish while its own kernel is executing")

    await work.start()
    with monkeypatch.context() as patch:
        patch.setattr(work.jobs, "wait", unexpected_wait)
        await _cell(kernel, """
h = session.checkpoint()
notice = h.wait(timeout_s=10)
assert notice['status'] == 'deferred'
assert notice['job_id'] == h.id
assert 'Finish this cell' in notice['message']
""", "defer")
    jobs = work.jobs.list(owner_kind="chat", owner_id=CHAT)
    assert len(jobs) == 1
    job = await work.jobs.wait(jobs[0].job_id, timeout_s=5)
    assert job.status == "succeeded" and job.progress["status"] == "captured"
    await _cell(kernel, """
assert h.refresh().metadata['status'] == 'succeeded'
assert session.continuity()['latest_checkpoint']['status'] == 'captured'
""", "inspect")
    assert len(kernel.artifact_store.list_scope(CHAT, kind="kernel_checkpoint_outcome")) == 1


@pytest.mark.asyncio
@pytest.mark.parametrize("retry", [False, True])
async def test_receipt_failure_keeps_worker_and_fences_stale_restore(kernel, monkeypatch, retry):
    _enable_recovery(kernel)
    initial = await _cell(kernel, "value = 'original'", "initial")
    saved = await kernel.checkpoint(CHAT)
    await _cell(kernel, "value = 'most recent'", "update")
    put = kernel.artifact_store.put_json

    def fail_receipt(value, *, kind, scope):
        if kind == "kernel_checkpoint_outcome":
            raise OSError("injected checkpoint receipt failure")
        return put(value, kind=kind, scope=scope)

    with monkeypatch.context() as patch:
        patch.setattr(kernel.artifact_store, "put_json", fail_receipt)
        if retry:
            refused = await kernel.release_idle(CHAT, expected_generation=initial.generation)
        else:
            refused = await kernel.restart(CHAT)
    assert refused["status"] == "checkpoint_failed"
    assert refused["checkpoint"]["status"] == "failed"
    assert refused["checkpoint"]["reason"] == "checkpoint_receipt_write_failed"
    current = kernel.continuity_status(CHAT)
    assert current["latest_checkpoint"]["kernel_generation"] == initial.generation
    assert current["latest_recoverable_checkpoint"]["evidence_ref"] == saved["evidence_ref"]
    assert current["latest_capsule"]["capsule_ref"] != saved["capsule_ref"]
    alive = await _cell(kernel, "print(value)", "after-refusal")
    assert alive.generation == initial.generation and alive.output.text().strip() == "most recent"

    if retry:
        completed = await kernel.release_idle(CHAT, expected_generation=initial.generation)
        assert completed["status"] == "closed"
        assert completed["checkpoint"]["status"] == "captured"
    else:
        # Simulate losing the process before an operator can retry the write.
        await kernel._leases[CHAT].close(reason="simulated_crash", hard=True)
    await kernel.shutdown()
    replacement = _replacement(kernel)
    try:
        status = replacement.status(CHAT)
        if retry:
            assert status["latest_recoverable_checkpoint"]["capsule_ref"] == (
                completed["checkpoint"]["capsule_ref"]
            )
        else:
            assert status["latest_checkpoint"]["reason"] == "checkpoint_receipt_missing"
            assert status["latest_recoverable_checkpoint"]["capsule_ref"] == saved["capsule_ref"]
        result = await _cell(replacement, "print(globals().get('value', 'empty'))", "verify")
        restore = replacement.status(CHAT)["latest_auto_restore"]
        assert result.output.text().strip() == ("most recent" if retry else "empty")
        assert restore["status"] == ("restored" if retry else "skipped")
    finally:
        await replacement.shutdown()


@pytest.mark.asyncio
async def test_legacy_checkpoint_without_attempt_record_is_still_discoverable(kernel):
    _enable_recovery(kernel)
    first = await _cell(kernel, "legacy = {'a': [4]}", "legacy")
    manifest = await kernel.create_capsule(runtime_chat_id=CHAT)
    kernel.artifact_store.put_json({
        "schema": KERNEL_CHECKPOINT_OUTCOME_SCHEMA,
        "runtime_chat_id": CHAT, "kernel_generation": first.generation,
        "status": "captured", "capsule_ref": manifest.artifact_ref,
    }, kind="kernel_checkpoint_outcome", scope=CHAT)
    await kernel._leases[CHAT].close(reason="simulated_crash", hard=True)
    await kernel.shutdown()
    replacement = _replacement(kernel)
    try:
        await _cell(replacement, "assert legacy == {'a': [4]}", "legacy-restore")
        assert replacement.status(CHAT)["latest_auto_restore"]["status"] == "restored"
    finally:
        await replacement.shutdown()


def test_invalid_nested_link_cannot_mutate_the_live_namespace():
    namespace = {"a": [1], "b": [[2]]}
    worker = KernelCapsuleWorker(
        SimpleNamespace(namespace=namespace, runtime_profile={}),
        reinstall_namespace=lambda _document: None, document={},
    )
    payload = worker.capture()
    row = next(item for item in payload["values"] if item["name"] == "b")
    row["requirements"]["container_links_v1"] = [[1, "a", 0]]
    namespace.clear()
    namespace["live"] = "preserve"
    with pytest.raises(ValueError, match="container links change"):
        worker.restore(payload)
    assert namespace == {"live": "preserve"}


@pytest.mark.asyncio
async def test_checkpoint_round_trip_preserves_order_and_nested_identity(kernel):
    _enable_recovery(kernel)
    await _cell(kernel, """
row = {'a': 1, 'z': 9}
a = b = []
c = [[], []]
nested = {'z': [], 'a': []}
sibling = nested['z']
t = ({'z': a, 'a': a}, a)
""", "seed")
    previous = await kernel.create_capsule(runtime_chat_id=CHAT)
    await _cell(kernel, """
row['a'] = row.pop('a')
c = [a, a]
""", "reorder")
    restart = await kernel.restart(CHAT)
    assert restart["status"] == "closed"
    restored = await _cell(kernel, """
assert list(row) == ['z', 'a']
assert a is b is c[0] is c[1] is t[0]['a'] is t[0]['z'] is t[1]
assert list(t[0]) == ['z', 'a']
assert nested['z'] is sibling and nested['a'] is not sibling
a.append(1)
assert c == [[1], [1]] and sibling == []
""", "assert")
    assert restored.generation > previous.kernel_generation
    latest = kernel._load_capsule_manifest(
        runtime_chat_id=CHAT, capsule_ref=restart["checkpoint"]["capsule_ref"], verify_values=True,
    )
    original = {item.name: item for item in previous.values}
    current = {item.name: item for item in latest.values}
    assert current["row"].sha256 != original["row"].sha256
    # Topology changes independently of value bytes during incremental capture.
    assert current["c"].artifact_ref == original["c"].artifact_ref
    assert current["c"].requirements["container_links_v1"]


@pytest.mark.asyncio
async def test_manager_inventory_counts_queued_cells_through_cancellation(kernel):
    kernel.registry.ensure_runtime(CHAT, is_new=True)
    kernel.catalog_service.select(CHAT, "build")
    entered = asyncio.Event()
    release = asyncio.Event()

    async def block(_args):
        entered.set()
        await release.wait()
        return "done"

    kernel.broker.registry.get("read_file").handler = block
    running = asyncio.create_task(_cell(kernel, "tools.read_file(path='gate')", "running"))
    tasks = [running]
    try:
        await asyncio.wait_for(entered.wait(), timeout=5)
        waiting = asyncio.create_task(_cell(kernel, "completed = 1", "waiting"))
        cancelled = asyncio.create_task(_cell(kernel, "cancelled = True", "cancelled"))
        tasks.extend([waiting, cancelled])
        await asyncio.sleep(0)
        row = kernel.live_inventory()[0]
        assert row["current_cell"] and row["queued_cells"] == 2
        cancelled.cancel()
        with pytest.raises(asyncio.CancelledError):
            await cancelled
        assert kernel.live_inventory()[0]["queued_cells"] == 1
        release.set()
        await asyncio.gather(running, waiting)
        assert kernel.live_inventory()[0]["queued_cells"] == 0
        assert kernel._leases[CHAT].admitted_cells == 0
        await _cell(kernel, "assert completed == 1 and 'cancelled' not in globals()", "check")
    finally:
        release.set()
        await asyncio.gather(*tasks, return_exceptions=True)

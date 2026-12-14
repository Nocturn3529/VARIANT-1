"""Host-owned lifecycle manager for persistent CPython workers."""

from __future__ import annotations

import asyncio
from contextlib import suppress, nullcontext
import base64
import json
import os
import re
import secrets
import sys
import time
import uuid
from pathlib import Path
from weakref import WeakValueDictionary
from typing import Any, Callable

from capability_broker import CapabilityRef
from core_invariants import canonical_digest
from execution_hosts.storage_ownership import check_storage_directory, check_storage_file
from project_context import current_project_context
from run_context import current_run_context
from session_catalog.profiles import is_action_surface
from work_fabric.scope import coerce_work_scope

from .cell_ledger import CELL_LEDGER_SCHEMA, KernelCellLedgerStore, cell_label
from .contracts import (
    ExecutionAdmission,
    KernelAutoRestoreError,
    KernelExecutionResult,
    KernelLimits,
    KernelUnavailable,
    explicit_workspace_requested,
    workspace_binding_notice,
)
from .continuity import KernelContinuityCoordinator
from .lease import KernelLease, _restrict_path, _safe_chat_dir
from .output import OUTPUT_EVENT_SCHEMA, CellOutput
from .resources import resource_status
from .ownership import KernelStorageOwnership, owner_state
from .runtime_profile import CORE_RUNTIME_PROFILE, runtime_profile
from .worker_path import packaged_kernel_executable
from .capsules import (
    KERNEL_CAPSULE_APP_VERSION,
    KernelCapsuleCompatibility,
    KernelCapsuleForkResult,
    KernelCapsuleInspection,
    KernelCapsuleLimits,
    KernelCapsuleManifest,
    KernelCapsuleRestoreResult,
    KernelCheckpointPolicy,
)


def _kernel_supervisor(limits: KernelLimits) -> str:
    configured = os.environ.get("VARIANT1_RUST_KERNEL_SUPERVISOR")
    if configured is None:
        return ""
    if not os.path.isabs(configured):
        raise KernelUnavailable("VARIANT1_RUST_KERNEL_SUPERVISOR requires an absolute executable path")
    try:
        path = os.path.realpath(configured, strict=True)
    except (OSError, ValueError) as exc:
        raise KernelUnavailable("Cannot resolve VARIANT1_RUST_KERNEL_SUPERVISOR") from exc
    if not os.path.isfile(path) or not os.access(path, os.X_OK) or (
        sys.platform == "win32" and not path.lower().endswith(".exe")
    ):
        raise KernelUnavailable("VARIANT1_RUST_KERNEL_SUPERVISOR must point to an executable file")
    if sys.platform == "win32" and limits.max_processes == 1:
        raise KernelUnavailable(
            "VARIANT1_RUST_KERNEL_SUPERVISOR and its worker cannot share a Windows Job with max_processes=1"
        )
    return path


class KernelRuntimeManager:
    """Process service mapping durable chat IDs to lazy kernel leases."""

    def __init__(
        self,
        *,
        registry: Any,
        broker: Any,
        artifact_store: Any,
        root: str,
        instance_id: str,
        app_root: str,
        limits: KernelLimits | None = None,
        worker_executable: str = "",
        catalog_service: Any = None,
        new_kernel_allowed: Callable[[], bool] | None = None,
        fanout_limit_resolver: Callable[[str], int] | None = None,
        capsule_limits: KernelCapsuleLimits | None = None,
        checkpoint_policy: KernelCheckpointPolicy | None = None,
        runtime_profile_id: str = CORE_RUNTIME_PROFILE,
        app_version: str = KERNEL_CAPSULE_APP_VERSION,
        cell_ledger_path: str = "",
    ) -> None:
        self.registry = registry
        self.broker = broker
        self.artifact_store = artifact_store
        self.root = os.path.abspath(root)
        self.instance_id = str(instance_id or uuid.uuid4().hex)
        self.app_root = os.path.abspath(app_root)
        self.limits = limits or KernelLimits()
        self.worker_executable = os.path.abspath(worker_executable) if worker_executable else ""
        self.kernel_supervisor = _kernel_supervisor(self.limits)
        self.catalog_service = catalog_service
        self.new_kernel_allowed = new_kernel_allowed or (lambda: True)
        self.fanout_limit_resolver = fanout_limit_resolver
        self.capsule_limits = capsule_limits or KernelCapsuleLimits()
        self.checkpoint_policy = checkpoint_policy or KernelCheckpointPolicy()
        self.runtime_profile = runtime_profile(runtime_profile_id)
        self.app_version = str(app_version or KERNEL_CAPSULE_APP_VERSION)
        ledger_path = (
            os.path.abspath(cell_ledger_path)
            if str(cell_ledger_path or "").strip()
            else os.path.join(os.path.dirname(self.root), "kernel-cells.sqlite3")
        )
        self._storage_owner = KernelStorageOwnership(
            self.root, ledger_path, self.instance_id, restrict=_restrict_path,
        )
        try:
            self.cell_ledger = KernelCellLedgerStore(ledger_path)
            self._recover_interrupted_cell_evidence()
            self._leases: dict[str, KernelLease] = {}
            self._last_exits: dict[str, dict[str, Any]] = {}
            self.continuity = KernelContinuityCoordinator(self)
            self._boot_locks: dict[str, asyncio.Lock] = {}
            self._cell_locks: WeakValueDictionary[str, asyncio.Lock] = WeakValueDictionary()
            self._cell_waiters: dict[tuple[str, int], int] = {}
            self._boot_slots = asyncio.Semaphore(max(1, self.limits.max_boot_concurrency))
            self._boot_tasks: set[asyncio.Task] = set()
            self._guard = asyncio.Lock()
            self._shutdown_lock = asyncio.Lock()
            self._closed = False
            self._shutting_down = False
            self._sweep_stale_roots()
        except BaseException:
            self._storage_owner.close()
            raise

    def fanout_limit(self, chat_id: str) -> int:
        """Return the host-owned nested batch cap for this chat's pinned route."""

        broker_limit = max(1, int(getattr(self.broker, "max_fanout", 8) or 8))
        resolver = self.fanout_limit_resolver
        if resolver is None:
            return broker_limit
        try:
            return max(1, min(int(resolver(str(chat_id)) or 1), broker_limit))
        except Exception:
            return 1

    def _recover_interrupted_cell_evidence(self) -> None:
        for pending in self.cell_ledger.unsettled():
            prior_instance = pending.pop('instance_id')
            evidence_owner = pending.pop('storage_owner', None)
            if prior_instance == self.instance_id:
                continue
            if (prior_instance not in self._storage_owner.prior_instances
                    and owner_state(evidence_owner) != 'dead'):
                self.emit('kernel:admission_owner_unverified', status='preserved',
                          execution_id=pending['execution_id'])
                continue
            result = {
                'schema': 'variant1.kernel-execution.v1', 'status': 'unknown_effect',
                'execution_id': pending['execution_id'], 'chat_id': pending['chat_id'],
                'kernel_generation': pending['kernel_generation'], 'duration_ms': None,
                'text': 'Host exited before cell completion was observed. Inspect existing effects; do not replay this source automatically.',
                'error': {'code':'kernel_host_interrupted', 'message':'Cell completion and effects are unknown after host exit.'},
            }
            try:
                artifact = self.artifact_store.put_json(result, kind='kernel_cell_result', scope=pending['chat_id'])
                self.cell_ledger.append(**pending, result_ref=artifact.ref, result_sha256=artifact.sha256,
                    status='unknown_effect', execution_count=0, completed_at=time.time(), duration_ms=0,
                    error_code='kernel_host_interrupted')
            except Exception as exc:
                self.emit('kernel:cell_ledger_failed', status='unknown_effect',
                          execution_id=pending['execution_id'], error=str(exc)[:500])

    @staticmethod
    def emit(event: str, **fields: Any) -> None:
        try:
            from observability.trace_events import record_trace_event

            record_trace_event(event, **fields)
        except Exception:
            pass

    def _sweep_stale_roots(self) -> None:
        root = self._storage_owner.checked_scratch()
        _restrict_path(str(root), directory=True)
        from file_paths import remove_tree

        for chat in os.scandir(root):
            if not chat.is_dir(follow_symlinks=False):
                self.emit('kernel:scratch_preserved', status='unknown_owner')
                continue
            try:
                with os.scandir(check_storage_directory(Path(chat.path), create=False)) as entries:
                    generations = list(entries)
            except (OSError, ValueError) as exc:
                self.emit('kernel:scratch_preserved', status='cleanup_unverified', error=str(exc)[:300])
                continue
            for generation in generations:
                if not generation.is_dir(follow_symlinks=False):
                    continue
                try:
                    path, info = check_storage_file(Path(generation.path) / "owner.json")
                    with path.open("rb") as stream:
                        if info is None or not os.path.samestat(info, os.fstat(stream.fileno())):
                            continue
                        raw = stream.read(8193)
                    owner = json.loads(raw) if len(raw) <= 8192 else None
                    dead = (isinstance(owner, dict)
                            and owner.get('instance_id') in self._storage_owner.prior_instances)
                    if not dead and owner_state(owner) != 'dead':
                        self.emit('kernel:scratch_preserved', status='owner_unverified')
                        continue
                    remove_tree(generation.path)
                    self.emit('kernel:scratch_reclaimed', status='reclaimed')
                except (OSError, ValueError, UnicodeError) as exc:
                    self.emit('kernel:scratch_preserved', status='cleanup_unverified', error=str(exc)[:300])
            with suppress(OSError):
                os.rmdir(chat.path)

    def worker_command(self, _control_path: str = "") -> list[str]:
        if self.worker_executable:
            if not os.path.isfile(self.worker_executable):
                raise KernelUnavailable(
                    f"configured Variant1Kernel executable is missing: {self.worker_executable}"
                )
            return [self.worker_executable]
        if getattr(sys, "frozen", False):
            candidate = packaged_kernel_executable()
            if not os.path.isfile(candidate):
                raise KernelUnavailable(
                    "packaged Variant1Kernel executable is missing; system Python fallback is forbidden"
                )
            return [candidate]
        worker_main = os.path.join(
            os.path.dirname(os.path.abspath(__file__)), "worker_main.py"
        )
        return [sys.executable, worker_main]

    def supervise_worker(self, command: list[str]) -> list[str]:
        if self.kernel_supervisor:
            return [self.kernel_supervisor, "--", *command]
        return command

    def namespace_document(
        self,
        chat_id: str,
        identity: Any,
        *,
        query: str = "",
    ) -> tuple[dict[str, Any], dict[str, CapabilityRef]]:
        if not is_action_surface(str(identity.action_surface)):
            raise KernelUnavailable(
                f"chat profile {identity.action_surface!r} does not admit ASTB"
            )
        if self.catalog_service is None:
            raise KernelUnavailable("capability catalog service is unavailable")
        document, refs = self.catalog_service.namespace_document(
            str(chat_id), identity, query=str(query or "")
        )
        document = dict(document)
        document["runtime_profile"] = self.runtime_profile.to_dict()
        return document, refs

    @staticmethod
    def _workspace_fingerprint(
        workspace_roots: tuple[str, ...],
        workspace_revision: int = 0,
    ) -> str:
        normalized = [
            os.path.normcase(os.path.abspath(str(path)))
            for path in workspace_roots
            if str(path or "").strip()
        ]
        return canonical_digest({
            "schema": "variant1.kernel-workspace-binding.v1",
            "revision": max(0, int(workspace_revision or 0)),
            "roots": normalized,
        })

    @staticmethod
    def _lease_identity_matches(
        lease: KernelLease,
        identity: Any,
        workspace_fingerprint: str = "",
    ) -> bool:
        pinned = lease.identity
        identity_matches = all(
            str(getattr(pinned, name, "") or "")
            == str(getattr(identity, name, "") or "")
            for name in (
                "action_surface",
                "provider_tool_schema_revision",
                "graph_revision",
                "catalog_release_id",
                "environment_digest",
                "trust_profile",
            )
        )
        return bool(
            identity_matches
            and lease.runtime_profile_digest == lease.manager.runtime_profile.digest
            and (
                not str(workspace_fingerprint or "")
                or lease.workspace_fingerprint == str(workspace_fingerprint)
            )
        )

    def _automatic_eviction_blocked(self, lease: KernelLease) -> bool:
        registry = getattr(getattr(self, "catalog_service", None), "runtime_registry", None)
        check = getattr(registry, "automatic_kernel_eviction_blocked", None)
        return callable(check) and check(lease.chat_id) is True

    async def _evict_for_capacity(self) -> None:
        await self.reap_idle()
        limit = int(self.limits.max_live_kernels)
        if limit <= 0:
            return
        while True:
            live = [lease for lease in self._leases.values() if not lease._closed]
            if len(live) < limit:
                return
            candidates = [lease for lease in live if lease.state == "ready" and not self._automatic_eviction_blocked(lease)]
            if not candidates:
                raise KernelUnavailable("all admitted kernel slots are busy or pinned by active runs")
            victim = min(candidates, key=lambda item: item.last_used_at)
            await self._close_lease_serialized(
                victim,
                reason="capacity_eviction",
            )

    async def _close_lease_serialized(
        self,
        lease: KernelLease,
        *,
        reason: str,
        hard: bool = False,
        expected_generation: int | None = None,
    ) -> dict[str, Any]:
        """Own teardown under the same per-chat lock used for boot/install."""

        lock = self._boot_locks.setdefault(str(lease.chat_id), asyncio.Lock())
        async with lock:
            current = self._leases.get(str(lease.chat_id))
            if expected_generation is not None:
                if current is not lease or lease._closed or lease.generation != expected_generation:
                    return self._superseded(expected_generation, current)
                if lease.admitted_cells or lease.state != "ready":
                    return {}
            if current is not lease or lease._closed:
                return {}
            if reason in {"operator_restart", "operator_release"}:
                policy = self.continuity._effective_checkpoint_policy(lease.chat_id)
                if policy.enabled and reason in policy.reasons:
                    if lease.admitted_cells or lease.state == "busy":
                        return {}
            automatic = reason in {"capacity_eviction", "idle_or_absolute_eviction", "operator_release"}
            registry = getattr(getattr(self, "catalog_service", None), "runtime_registry", None)
            claim = getattr(registry, "claim_kernel_retirement", None)
            fence = claim(lease.chat_id) if automatic and callable(claim) else nullcontext(True)
            with fence as allowed:
                if not allowed:
                    return {}
                return await self.continuity.close_lease_with_checkpoint(
                    lease, reason=reason, hard=hard,
                )

    def _require_kernel_admission(self) -> None:
        if self._closed or self._shutting_down:
            raise KernelUnavailable("kernel manager is shutting down")

    async def _lease(
        self,
        chat_id: str,
        identity: Any,
        workspace_root: str,
        workspace_fingerprint: str,
        *,
        workspace_roots: tuple[str, ...] = (),
        workspace_revision: int = 0,
        auto_restore: bool = True,
    ) -> KernelLease:
        clean = str(chat_id or "").strip()
        if not clean:
            raise ValueError("chat_id is required for a kernel")
        self._require_kernel_admission()
        effective_roots = tuple(
            os.path.abspath(str(path))
            for path in workspace_roots
            if str(path or "").strip()
        ) or (os.path.abspath(workspace_root),)
        effective_revision = max(0, int(workspace_revision or 0))
        lock = self._boot_locks.setdefault(clean, asyncio.Lock())
        async with lock:
            self._require_kernel_admission()
            existing = self._leases.get(clean)
            if (
                existing is not None
                and not existing._closed
                and (
                    existing.process is None
                    or existing.process.poll() is not None
                )
            ):
                await existing.close(reason="dead_generation_reaped", hard=True)
                existing = None
            if existing is not None and not existing._closed:
                reusable = existing.state in {"ready", "busy"}
                if reusable:
                    existing.require_scratch()
                if reusable and self._lease_identity_matches(existing, identity, workspace_fingerprint):
                    if auto_restore:
                        await self.continuity.maybe_auto_restore(existing)
                    else:
                        existing._auto_restore_attempted = True
                    return existing
                if existing.state == "busy":
                    async with existing.execution_lock:
                        self._require_kernel_admission()
                        if not existing._closed:
                            await existing.close(
                                reason="runtime_identity_changed", hard=True
                            )
                if not existing._closed:
                    await existing.close(
                        reason="runtime_identity_changed", hard=True
                    )
            if not bool(self.new_kernel_allowed()):
                raise KernelUnavailable(
                    "starting new VARIANT-1 kernels is disabled by host policy"
                )
            async with self._boot_slots:
                self._require_kernel_admission()
                current_task = asyncio.current_task()
                if current_task is None:
                    raise KernelUnavailable("kernel boot has no owning task")
                async with self._guard:
                    self._require_kernel_admission()
                    self._boot_tasks.add(current_task)
                try:
                    last_error: BaseException | None = None
                    for boot_attempt in range(2):
                        self._require_kernel_admission()
                        await self._evict_for_capacity()
                        self._require_kernel_admission()
                        root = self._storage_owner.checked_scratch()
                        try:
                            chat_root = str(check_storage_directory(root / _safe_chat_dir(clean)))
                        except (OSError, ValueError) as exc:
                            raise KernelUnavailable("Kernel chat directory is unavailable") from exc
                        _restrict_path(chat_root, directory=True)
                        floor = self.cell_ledger.generation_floor(clean)
                        generation = int(self.registry.advance_kernel_generation(
                            clean, generation_floor=floor,
                        ))
                        generation_root = os.path.join(
                            chat_root,
                            f"generation-{generation:08d}-{secrets.token_hex(8)}",
                        )
                        lease = KernelLease(
                            manager=self,
                            chat_id=clean,
                            generation=generation,
                            identity=identity,
                            generation_root=generation_root,
                            workspace_root=workspace_root,
                            workspace_fingerprint=workspace_fingerprint,
                            workspace_roots=effective_roots,
                            workspace_revision=effective_revision,
                        )
                        try:
                            self.registry.install_kernel_lease(clean, lease)
                        except Exception as exc:
                            await lease.close(
                                reason="registry_install_failed", hard=True
                            )
                            raise KernelUnavailable(
                                "kernel lease registration was rejected"
                            ) from exc
                        self._leases[clean] = lease
                        try:
                            self._require_kernel_admission()
                            await lease.start()
                            self._require_kernel_admission()
                            if auto_restore:
                                await self.continuity.maybe_auto_restore(lease)
                            else:
                                lease._auto_restore_attempted = True
                            return lease
                        except KernelUnavailable as exc:
                            if isinstance(exc, KernelAutoRestoreError):
                                raise
                            last_error = exc
                            self.emit(
                                "kernel:boot_retry",
                                status="error",
                                chat_id=clean,
                                kernel_generation=generation,
                                attempt=boot_attempt + 1,
                                error=str(exc)[:500],
                            )
                            if boot_attempt:
                                raise
                    assert last_error is not None
                    raise last_error
                finally:
                    async with self._guard:
                        self._boot_tasks.discard(current_task)

    def lease_closed(self, chat_id: str, lease: KernelLease) -> None:
        self._last_exits[str(chat_id)] = {
            "reason": str(getattr(lease, "close_reason", "") or "unknown"),
            "at": time.time(),
            "generation": int(lease.generation),
        }
        if self._leases.get(str(chat_id)) is lease:
            self._leases.pop(str(chat_id), None)
        with suppress(Exception):
            self.registry.remove_kernel_lease(str(chat_id), lease)

    async def execute(
        self,
        *,
        chat_id: str,
        code: str,
        run_id: str,
        outer_tool_call_id: str,
        workspace_roots: tuple[str, ...] = (),
        work_scope: dict[str, Any] | None = None,
        cancellation: Any = None,
        on_chunk: Callable[[dict[str, Any]], Any] | None = None,
        timeout_s: float | None = None,
    ) -> KernelExecutionResult:
        if self._closed:
            raise KernelUnavailable("kernel manager is shut down")
        roots = tuple(os.path.abspath(path) for path in workspace_roots if str(path or "").strip())
        workspace_root = roots[0] if roots else self.app_root
        effective_roots = roots or (workspace_root,)
        requested_scope = coerce_work_scope(work_scope)
        workspace_revision = int(requested_scope.workspace_revision or 0)
        workspace_fingerprint = self._workspace_fingerprint(
            effective_roots, workspace_revision
        )
        lease = None
        namespace_document: dict[str, Any] = {}
        refs: dict[str, Any] = {}
        identity = None
        for _identity_attempt in range(3):
            record = self.registry.ensure_runtime(chat_id)
            identity = record.identity
            if not is_action_surface(identity.action_surface):
                raise KernelUnavailable(
                    f"chat profile {identity.action_surface!r} does not admit persistent Python"
                )
            lease = await self._lease(
                chat_id,
                identity,
                workspace_root,
                workspace_fingerprint,
                workspace_roots=effective_roots,
                workspace_revision=workspace_revision,
            )
            namespace_document, refs = self.namespace_document(chat_id, identity)
            current_identity = self.registry.ensure_runtime(chat_id).identity
            if current_identity == identity:
                identity = current_identity
                break
        else:
            raise KernelUnavailable(
                "chat runtime identity did not stabilize during kernel admission"
            )
        assert lease is not None and identity is not None
        lease.identity = identity
        lease._refs.update(refs)
        admitted_scope = requested_scope.with_updates(
            chat_id=str(chat_id),
            kernel_generation=int(lease.generation),
            catalog_release_id=str(identity.catalog_release_id),
        )
        admission = ExecutionAdmission(
            execution_id="cell_" + uuid.uuid4().hex,
            chat_id=str(chat_id),
            run_id=str(run_id or "kernel-run"),
            outer_tool_call_id=str(outer_tool_call_id or "ipython-call"),
            generation=lease.generation,
            catalog_release_id=str(identity.catalog_release_id),
            mount_revision=int(identity.mount_revision or 0),
            selected_category_id=str(identity.selected_category_id or ""),
            overlay_revision=int(identity.overlay_revision or 0),
            environment_digest=str(identity.environment_digest),
            workspace_root_ids=effective_roots,
            retained_capability_ref_ids=tuple(
                str(ref_id)
                for ref_id in (
                    namespace_document.get("retained_capability_ref_ids") or ()
                )
                if str(ref_id)
            ),
            work_scope=admitted_scope,
            namespace_document=namespace_document,
            cancellation=cancellation,
        )
        key = (lease.chat_id, lease.generation)
        lock = self._cell_locks.setdefault(str(chat_id), asyncio.Lock())
        lease.admitted_cells += 1
        try:
            self._cell_waiters[key] = self._cell_waiters.get(key, 0) + 1
            try:
                await lock.acquire()
            finally:
                self._cell_waiters[key] -= 1
                if not self._cell_waiters[key]:
                    del self._cell_waiters[key]
            try:
                return await self._execute_admitted(lease, admission, str(code), on_chunk, timeout_s)
            finally:
                lock.release()
        finally:
            lease.admitted_cells -= 1

    async def _execute_admitted(self, lease, admission, code, on_chunk, timeout_s):
        lease.require_scratch()
        started_at = time.time()
        context = dict(
            execution_id=admission.execution_id, chat_id=admission.chat_id,
            run_id=admission.run_id, outer_tool_call_id=admission.outer_tool_call_id,
            kernel_generation=lease.generation, workspace_revision=admission.work_scope.workspace_revision,
            workspace_fingerprint=lease.workspace_fingerprint, workspace_root_ids=admission.workspace_root_ids,
            work_scope=admission.work_scope.to_dict(), started_at=started_at,
        )
        interrupted = None

        async def owned_write(write):
            nonlocal interrupted
            task = asyncio.create_task(asyncio.to_thread(write))
            while not task.done():
                try:
                    await asyncio.shield(task)
                except asyncio.CancelledError as exc:
                    interrupted = interrupted or exc
            return task.result()

        def admit():
            source_error = ""
            try:
                source = self.artifact_store.put_text(code, kind="kernel_cell_source", scope=admission.chat_id)
            except Exception as exc:
                source = None
                source_error = f"{type(exc).__name__}: {exc}"[:500]
            context["source_ref"] = str(source.ref) if source else ""
            context["source_sha256"] = str(source.sha256) if source else ""
            self.cell_ledger.admit(self.instance_id, {**context, "storage_owner": dict(self._storage_owner.identity)})
            return source_error

        pre_error = ""
        try:
            pre_error = await owned_write(admit)
        except Exception as exc:
            pre_error = f"{type(exc).__name__}: {exc}"[:500]
            self.emit("kernel:cell_admission_evidence_failed", status="failed",
                      execution_id=admission.execution_id, error=pre_error)
            result = KernelExecutionResult(
                execution_id=admission.execution_id, chat_id=admission.chat_id, generation=lease.generation,
                status="error", output=CellOutput(), error_code="cell_admission_failed",
                error_message="Cell could not be admitted to the execution ledger. No code ran.",
            )
        else:
            try:
                if interrupted is not None:
                    raise interrupted
                result = await lease.execute(code, admission, on_chunk=on_chunk, timeout_s=timeout_s)
            except BaseException as exc:
                interrupted = exc
                result = getattr(exc, "kernel_result", None)
                if not isinstance(result, KernelExecutionResult):
                    cancelled = isinstance(exc, asyncio.CancelledError)
                    result = KernelExecutionResult(
                        execution_id=admission.execution_id, chat_id=admission.chat_id, generation=lease.generation,
                        status="cancelled" if cancelled else "unknown_effect", output=CellOutput(),
                        error_code="cancelled" if cancelled else "kernel_execution_interrupted",
                        error_message="Execution was interrupted; inspect existing effects before retrying.",
                        duration_ms=(time.time() - started_at) * 1000, hard_restarted=lease._closed,
                    )
        completed_at = time.time()

        def settle():
            output = self.artifact_store.put_json(result.output.evidence(), kind="kernel_output_evidence", scope=admission.chat_id)
            result.output_evidence_ref = str(output.ref)
            result.output_evidence_sha256 = str(output.sha256)
            result.output_evidence_bytes = int(output.bytes)
            if not context.get("source_ref"):
                raise RuntimeError(f"Kernel cell source artifact is unavailable: {pre_error}")
            artifact = self.artifact_store.put_json(result.to_dict(), kind="kernel_cell_result", scope=admission.chat_id)
            record = self.cell_ledger.append(
                **context, result_ref=str(artifact.ref), result_sha256=str(artifact.sha256),
                status=result.status, execution_count=int(result.execution_count), completed_at=completed_at,
                duration_ms=float(result.duration_ms), error_code=result.error_code,
            )
            result.ledger_sequence = int(record.sequence)
            result.source_ref = context["source_ref"]
            result.result_ref = str(artifact.ref)

        try:
            await owned_write(settle)
        except Exception as exc:
            result.source_ref = context.get("source_ref", "")
            result.ledger_error = pre_error or f"{type(exc).__name__}: {exc}"[:500]
            self.emit("kernel:cell_ledger_failed", status="unknown_effect", chat_id=admission.chat_id,
                      execution_id=admission.execution_id, error=result.ledger_error)
        if interrupted is not None:
            if isinstance(interrupted, asyncio.CancelledError):
                interrupted.kernel_result = result
            raise interrupted
        return result

    def continuity_status(self, runtime_chat_id: str) -> dict[str, Any]:
        return self.continuity.continuity_status(runtime_chat_id)

    def configure_continuity(
        self,
        runtime_chat_id: str,
        *,
        checkpoint_enabled: bool | None = None,
        restore_on_boot: bool | None = None,
        inherit_defaults: bool = False,
        configured_by: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        return self.continuity.configure_continuity(
            runtime_chat_id,
            checkpoint_enabled=checkpoint_enabled,
            restore_on_boot=restore_on_boot,
            inherit_defaults=inherit_defaults,
            configured_by=configured_by,
        )

    async def create_capsule(
        self,
        *,
        runtime_chat_id: str,
        workspace_roots: tuple[str, ...] = (),
        workspace_digest: str = "",
        _lifecycle_checkpoint: bool = False,
    ) -> KernelCapsuleManifest:
        return await self.continuity.create_capsule(
            runtime_chat_id=runtime_chat_id,
            workspace_roots=workspace_roots,
            workspace_digest=workspace_digest,
            _lifecycle_checkpoint=_lifecycle_checkpoint,
        )

    def _load_capsule_manifest(
        self,
        *,
        runtime_chat_id: str,
        capsule_ref: str,
        verify_values: bool,
    ) -> KernelCapsuleManifest:
        return self.continuity._load_capsule_manifest(
            runtime_chat_id=runtime_chat_id,
            capsule_ref=capsule_ref,
            verify_values=verify_values,
        )

    def _record_capsule_pointer(
        self,
        manifest: KernelCapsuleManifest,
        *,
        reason: str,
    ) -> str:
        return self.continuity._record_capsule_pointer(
            manifest,
            reason=reason,
        )

    def _persist_checkpoint_outcome(
        self,
        outcome: dict[str, Any],
    ) -> dict[str, Any]:
        return self.continuity._persist_checkpoint_outcome(outcome)

    def _capsule_compatibility(
        self,
        manifest: KernelCapsuleManifest,
        *,
        identity: Any,
        workspace_digest: str,
    ) -> KernelCapsuleCompatibility:
        return self.continuity._capsule_compatibility(
            manifest,
            identity=identity,
            workspace_digest=workspace_digest,
        )

    def inspect_capsule(
        self,
        *,
        runtime_chat_id: str,
        capsule_ref: str,
        workspace_digest: str = "",
    ) -> KernelCapsuleInspection:
        return self.continuity.inspect_capsule(
            runtime_chat_id=runtime_chat_id,
            capsule_ref=capsule_ref,
            workspace_digest=workspace_digest,
        )

    async def restore_capsule(
        self,
        *,
        runtime_chat_id: str,
        capsule_ref: str,
        workspace_roots: tuple[str, ...] = (),
        workspace_digest: str = "",
        workspace_revision: int = 0,
        require_compatible: bool = True,
        _suppress_auto_restore: bool = True,
        _target_lease: KernelLease | None = None,
    ) -> KernelCapsuleRestoreResult:
        return await self.continuity.restore_capsule(
            runtime_chat_id=runtime_chat_id,
            capsule_ref=capsule_ref,
            workspace_roots=workspace_roots,
            workspace_digest=workspace_digest,
            workspace_revision=workspace_revision,
            require_compatible=require_compatible,
            _suppress_auto_restore=_suppress_auto_restore,
            _target_lease=_target_lease,
        )

    async def fork_capsule(
        self,
        *,
        source_runtime_chat_id: str,
        target_runtime_chat_id: str,
        capsule_ref: str = "",
        source_workspace_roots: tuple[str, ...] = (),
        source_workspace_digest: str = "",
        target_workspace_roots: tuple[str, ...] = (),
        target_workspace_digest: str = "",
    ) -> KernelCapsuleForkResult:
        return await self.continuity.fork_capsule(
            source_runtime_chat_id=source_runtime_chat_id,
            target_runtime_chat_id=target_runtime_chat_id,
            capsule_ref=capsule_ref,
            source_workspace_roots=source_workspace_roots,
            source_workspace_digest=source_workspace_digest,
            target_workspace_roots=target_workspace_roots,
            target_workspace_digest=target_workspace_digest,
        )

    @staticmethod
    def _superseded(expected_generation: int, lease: KernelLease | None) -> dict[str, Any]:
        return {
            "status": "superseded",
            "expected_generation": expected_generation,
            "current_generation": lease.generation if lease and not lease._closed else 0,
        }

    async def checkpoint(
        self,
        runtime_chat_id: str,
        *,
        reason: str = "model_requested",
        expected_generation: int | None = None,
    ) -> dict[str, Any]:
        chat_id = str(runtime_chat_id or "").strip()
        async with self._boot_locks.setdefault(chat_id, asyncio.Lock()):
            if expected_generation is not None:
                lease = self._leases.get(chat_id)
                if lease is None or lease._closed or lease.generation != expected_generation:
                    return self._superseded(expected_generation, lease)
                if lease.admitted_cells or lease.state != "ready":
                    return {"status": "busy"}
            return await self.continuity.checkpoint(chat_id, reason=reason)

    async def bounded_namespace_view(
        self,
        runtime_chat_id: str,
        *,
        limit: int = 100,
    ) -> dict[str, Any]:
        return await self.continuity.bounded_namespace_view(
            runtime_chat_id,
            limit=limit,
        )

    async def interrupt(
        self,
        runtime_chat_id: str,
        *,
        intent: str = "stop",
        expected_generation: int | None = None,
        expected_execution_id: str | None = None,
    ) -> dict[str, Any]:
        """Request a targeted active-cell interrupt.

        Explicit cell interruption with steer intent waits for an
        uncooperative cell's safe boundary.  Generic/direct interruption
        defaults to terminal Stop and retains the lease's hard-escalation path.
        Ordinary chat steering does not invoke this control.
        """

        chat_id = str(runtime_chat_id or "").strip()
        if not chat_id:
            raise ValueError("runtime_chat_id is required")
        lease = self._leases.get(chat_id)
        if expected_generation is not None and (
            lease is None or lease._closed or lease.generation != expected_generation
        ):
            return self._superseded(expected_generation, lease)
        if lease is None or lease._closed:
            return {
                "schema": "variant1.kernel-control.v1",
                "runtime_chat_id": chat_id,
                "operation": "interrupt",
                "status": "absent",
                "kernel_generation": 0,
            }
        if lease.state != "busy":
            return {
                "schema": "variant1.kernel-control.v1",
                "runtime_chat_id": chat_id,
                "operation": "interrupt",
                "status": "idle",
                "kernel_generation": int(lease.generation),
            }
        selected_intent = "steer" if str(intent) == "steer" else "stop"
        execution_id = lease._request_interrupt(
            intent=selected_intent, send=False, expected_execution_id=expected_execution_id,
        )
        if not execution_id and expected_execution_id is not None:
            return self._superseded(lease.generation, lease)
        if not execution_id:
            return {
                "schema": "variant1.kernel-control.v1",
                "runtime_chat_id": chat_id,
                "operation": "interrupt",
                "status": "host_operation_not_interruptible",
                "kernel_generation": int(lease.generation),
            }
        self.emit(
            "kernel:interrupt_requested",
            status="ok",
            chat_id=chat_id,
            kernel_generation=int(lease.generation),
            intent=selected_intent,
        )
        return {
            "schema": "variant1.kernel-control.v1",
            "runtime_chat_id": chat_id,
            "operation": "interrupt",
            "status": "requested",
            "intent": selected_intent,
            "hard_kill_on_grace": selected_intent == "stop",
            "kernel_generation": int(lease.generation),
            "execution_ids": [execution_id],
        }

    async def restart(
        self,
        runtime_chat_id: str,
        *,
        reason: str = "operator_restart",
        expected_generation: int | None = None,
    ) -> dict[str, Any]:
        """Fence and close one live generation; the next cell boots a new one."""

        chat_id = str(runtime_chat_id or "").strip()
        if not chat_id:
            raise ValueError("runtime_chat_id is required")
        lease = self._leases.get(chat_id)
        if expected_generation is not None and (
            lease is None or lease._closed or lease.generation != expected_generation
        ):
            return self._superseded(expected_generation, lease)
        if lease is None or lease._closed:
            return {
                "schema": "variant1.kernel-control.v1",
                "runtime_chat_id": chat_id,
                "operation": "restart",
                "status": "already_absent",
                "previous_generation": 0,
                "next_generation": "lazy",
            }
        previous = int(lease.generation)
        selected_reason = str(reason or "operator_restart")
        if selected_reason == "operator_restart" and lease.state == "busy":
            policy = self.continuity._effective_checkpoint_policy(chat_id)
            if policy.enabled and selected_reason in policy.reasons:
                return {"schema": "variant1.kernel-control.v1", "runtime_chat_id": chat_id,
                        "operation": "restart", "status": "busy", "previous_generation": previous,
                        "next_generation": previous}
        if expected_generation is None and lease.state == "busy" and lease._admissions:
            with suppress(Exception):
                lease._send_interrupt(intent="stop")
        checkpoint = await self._close_lease_serialized(
            lease,
            reason=selected_reason,
            hard=True,
            expected_generation=expected_generation,
        )
        if checkpoint.get("status") == "superseded":
            return checkpoint
        return {
            "schema": "variant1.kernel-control.v1",
            "runtime_chat_id": chat_id,
            "operation": "restart",
            "status": ("closed" if lease._closed else
                       "checkpoint_failed" if checkpoint.get("status") == "failed" else "busy"),
            "previous_generation": previous,
            "next_generation": "lazy" if lease._closed else previous,
            "checkpoint": checkpoint,
        }

    def execution_history(
        self,
        runtime_chat_id: str,
        *,
        after_sequence: int = 0,
        through_sequence: int | None = None,
        limit: int = 100,
        tail: int | None = None,
        labels: bool = False,
    ) -> dict[str, Any]:
        """Return a bounded monotonic page from the durable cell ledger.

        ``tail`` returns the newest cells instead (oldest first) and ignores
        ``after_sequence``. ``labels`` adds a display label per cell, which
        reads each cell's source artifact; only interactive views request it.
        """

        chat_id = str(runtime_chat_id or "").strip()
        if not chat_id:
            raise ValueError("runtime_chat_id is required")
        if tail is not None:
            rows = self.cell_ledger.tail(chat_id, limit=max(1, min(int(tail), 50)))
        else:
            rows = self.cell_ledger.list(
                chat_id,
                after_sequence=max(0, int(after_sequence or 0)),
                through_sequence=through_sequence,
                limit=max(1, min(int(limit or 100), 500)),
            )
        items = []
        for row in rows:
            item = row.to_dict()
            if not labels:
                items.append(item)
                continue
            try:
                source = self.artifact_store.read_bytes_scoped(
                    row.source_ref, chat_id
                ).decode("utf-8", errors="replace") if row.source_ref else ""
                item["label"] = cell_label(source)
            except Exception:
                item["label"] = ""
            items.append(item)
        return {
            "schema": CELL_LEDGER_SCHEMA,
            "runtime_chat_id": chat_id,
            "items": items,
            "after_sequence": max(0, int(after_sequence or 0)),
            "next_sequence": (
                int(rows[-1].sequence)
                if rows else max(0, int(after_sequence or 0))
            ),
            "limit": max(1, min(int(limit or 100), 500)),
            "through_sequence": None if through_sequence is None else max(0, int(through_sequence)),
        }

    def _output_descriptor_value(
        self,
        descriptor: Any,
        *,
        chat_id: str,
        binary_as_base64: bool = False,
    ) -> tuple[bool, Any]:
        """Resolve one bounded output body without guessing its representation."""

        if not isinstance(descriptor, dict):
            return False, None
        storage = str(descriptor.get("storage") or "")
        encoding = str(descriptor.get("encoding") or "")
        if storage == "inline":
            return True, descriptor.get("data")
        if storage != "artifact":
            return False, None
        artifact = descriptor.get("artifact")
        if not isinstance(artifact, dict):
            return False, None
        ref = str(artifact.get("ref") or "")
        if not ref:
            return False, None
        raw = self.artifact_store.read_bytes_scoped(ref, chat_id)
        if encoding == "binary":
            return (
                True,
                base64.b64encode(raw).decode("ascii")
                if binary_as_base64
                else raw,
            )
        if encoding == "json":
            return True, json.loads(raw.decode("utf-8", errors="strict"))
        return True, raw.decode("utf-8", errors="strict")

    @staticmethod
    def _notebook_output_metadata(
        value: Any,
        *,
        display_id: str = "",
    ) -> dict[str, Any]:
        metadata = dict(value) if isinstance(value, dict) else {}
        if display_id:
            existing = metadata.get("variant1")
            variant1 = dict(existing) if isinstance(existing, dict) else {}
            variant1["display_id"] = display_id
            metadata["variant1"] = variant1
        return metadata

    def _notebook_outputs_from_evidence(
        self,
        evidence: Any,
        *,
        chat_id: str,
    ) -> list[dict[str, Any]]:
        """Reduce raw output events to valid final nbformat output objects."""

        if not isinstance(evidence, dict):
            return []
        events = evidence.get("events")
        if not isinstance(events, list):
            return []
        outputs: list[dict[str, Any]] = []
        clear_on_next = False
        for event in events:
            if not isinstance(event, dict):
                continue
            event_type = str(event.get("type") or "")
            if event_type == "clear_output":
                if bool(event.get("wait")):
                    clear_on_next = True
                else:
                    outputs.clear()
                    clear_on_next = False
                continue
            if event_type not in {
                "display_data",
                "error",
                "execute_result",
                "stream",
                "update_display_data",
            }:
                continue
            if clear_on_next:
                outputs.clear()
                clear_on_next = False

            if event_type == "stream":
                present, body = self._output_descriptor_value(
                    event.get("body"), chat_id=chat_id
                )
                if present:
                    outputs.append({
                        "name": str(event.get("name") or "stdout"),
                        "output_type": "stream",
                        "text": str(body).splitlines(keepends=True),
                    })
                continue

            if event_type == "error":
                name_present, name = self._output_descriptor_value(
                    event.get("ename"), chat_id=chat_id
                )
                value_present, value = self._output_descriptor_value(
                    event.get("evalue"), chat_id=chat_id
                )
                trace_present, traceback_value = self._output_descriptor_value(
                    event.get("traceback"), chat_id=chat_id
                )
                traceback_rows = (
                    [str(item) for item in traceback_value]
                    if trace_present and isinstance(traceback_value, list)
                    else []
                )
                outputs.append({
                    "ename": str(name) if name_present else "ExecutionError",
                    "evalue": str(value) if value_present else "",
                    "output_type": "error",
                    "traceback": traceback_rows,
                })
                continue

            raw_bundle = event.get("data")
            bundle: dict[str, Any] = {}
            if isinstance(raw_bundle, dict):
                for raw_media_type, descriptor in raw_bundle.items():
                    media_type = str(raw_media_type or "")
                    present, value = self._output_descriptor_value(
                        descriptor,
                        chat_id=chat_id,
                        binary_as_base64=True,
                    )
                    if media_type and present:
                        bundle[media_type] = value
            metadata_present, metadata_value = self._output_descriptor_value(
                event.get("metadata"), chat_id=chat_id
            )
            display_id = str(event.get("display_id") or "")
            metadata = self._notebook_output_metadata(
                metadata_value if metadata_present else {},
                display_id=display_id,
            )
            if event_type == "update_display_data":
                if not display_id:
                    continue
                for previous in outputs:
                    if str(previous.get("_variant1_display_id") or "") != display_id:
                        continue
                    if previous.get("output_type") not in {
                        "display_data",
                        "execute_result",
                    }:
                        continue
                    previous["data"] = bundle
                    previous["metadata"] = metadata
                continue

            output: dict[str, Any] = {
                "data": bundle,
                "metadata": metadata,
                "output_type": event_type,
            }
            if event_type == "execute_result":
                count = int(event.get("execution_count") or 0)
                output["execution_count"] = count if count else None
            if display_id:
                output["_variant1_display_id"] = display_id
            outputs.append(output)

        for output in outputs:
            output.pop("_variant1_display_id", None)
        return outputs

    def export_notebook(
        self,
        runtime_chat_id: str,
        *,
        after_sequence: int = 0,
        limit: int = 200,
    ) -> dict[str, Any]:
        """Materialize a bounded notebook projection from immutable ledger artifacts."""

        chat_id = str(runtime_chat_id or "").strip()
        if not chat_id:
            raise ValueError("runtime_chat_id is required")
        rows = self.cell_ledger.list(
            chat_id,
            after_sequence=max(0, int(after_sequence or 0)),
            limit=max(1, min(int(limit or 200), 500)),
        )
        cells: list[dict[str, Any]] = []
        for row in rows:
            source = self.artifact_store.read_bytes_scoped(
                row.source_ref, chat_id
            ).decode("utf-8", errors="strict")
            raw_result = self.artifact_store.read_bytes_scoped(
                row.result_ref, chat_id
            )
            decoded = json.loads(raw_result.decode("utf-8", errors="strict"))
            outputs: list[dict[str, Any]] = []
            output_evidence_ref = ""
            output_evidence_sha256 = ""
            output_event_bounds: dict[str, Any] = {}
            if isinstance(decoded, dict):
                output_evidence = decoded.get("output_evidence")
                if isinstance(output_evidence, dict):
                    output_evidence_ref = str(output_evidence.get("ref") or "")
                    output_evidence_sha256 = str(
                        output_evidence.get("sha256") or ""
                    )
            if output_evidence_ref:
                raw_evidence = self.artifact_store.read_bytes_scoped(
                    output_evidence_ref, chat_id
                )
                evidence = json.loads(raw_evidence.decode("utf-8", errors="strict"))
                outputs = self._notebook_outputs_from_evidence(
                    evidence,
                    chat_id=chat_id,
                )
                if isinstance(evidence, dict) and isinstance(evidence.get("bounds"), dict):
                    output_event_bounds = dict(evidence["bounds"])
            cells.append({
                "cell_type": "code",
                "id": f"cell-{row.sequence}",
                "execution_count": (
                    int(row.execution_count) if row.execution_count else None
                ),
                "metadata": {
                    "variant1": {
                        "execution_id": row.execution_id,
                        "ledger_sequence": int(row.sequence),
                        "kernel_generation": int(row.kernel_generation),
                        "status": row.status,
                        "workspace_revision": int(row.workspace_revision),
                        "workspace_fingerprint": row.workspace_fingerprint,
                        "source_ref": row.source_ref,
                        "result_ref": row.result_ref,
                        "output_event_schema": (
                            OUTPUT_EVENT_SCHEMA if output_evidence_ref else None
                        ),
                        "output_evidence_ref": output_evidence_ref or None,
                        "output_evidence_sha256": output_evidence_sha256 or None,
                        "output_event_bounds": output_event_bounds,
                    }
                },
                "outputs": outputs,
                "source": source.splitlines(keepends=True),
            })
        notebook = {
            "cells": cells,
            "metadata": {
                "kernelspec": {
                    "display_name": "VARIANT-1 Python",
                    "language": "python",
                    "name": "python3",
                },
                "language_info": {"name": "python"},
                "variant1": {
                    "schema": "variant1.kernel-notebook-export.v1",
                    "runtime_chat_id": chat_id,
                    "after_sequence": max(0, int(after_sequence or 0)),
                    "last_sequence": int(rows[-1].sequence) if rows else 0,
                },
            },
            "nbformat": 4,
            "nbformat_minor": 5,
        }
        artifact = self.artifact_store.put_json(
            notebook,
            kind="kernel_notebook",
            scope=chat_id,
        )
        return {
            "schema": "variant1.kernel-notebook-export.v1",
            "runtime_chat_id": chat_id,
            "artifact_ref": str(artifact.ref),
            "sha256": str(artifact.sha256),
            "bytes": int(artifact.bytes),
            "cells": len(cells),
            "last_sequence": int(rows[-1].sequence) if rows else 0,
        }

    async def reap_idle(self) -> int:
        now = time.monotonic()
        victims = [
            lease for lease in list(self._leases.values())
            if lease.state == "ready"
            and not self._automatic_eviction_blocked(lease)
            and (
                (self.limits.idle_lifetime_s > 0
                 and now - lease.last_used_at >= self.limits.idle_lifetime_s)
                or (self.limits.absolute_lifetime_s > 0
                    and now - lease.created_at >= self.limits.absolute_lifetime_s)
            )
        ]
        closed = 0
        for lease in victims:
            await self._close_lease_serialized(
                lease,
                reason="idle_or_absolute_eviction",
            )
            closed += int(lease._closed)
        return closed

    async def close_chat(self, chat_id: str, *, reason: str = "chat_closed") -> bool:
        lease = self._leases.get(str(chat_id))
        if lease is None:
            return False
        await self._close_lease_serialized(
            lease,
            reason=str(reason or "chat_closed"),
            hard=True,
        )
        return True

    def _lease_resource_status(self, lease: KernelLease) -> dict[str, Any]:
        return resource_status(lease, self.limits, self.capsule_limits)

    def _last_cell(self, chat_id: str) -> dict[str, Any] | None:
        try:
            record = self.cell_ledger.latest(chat_id)
        except Exception:
            return None
        if record is None:
            return None
        row = record.to_dict()
        return {key: row[key] for key in (
            "execution_id", "status", "duration_ms", "error_code", "completed_at")}

    def _queued_cells(self, lease: KernelLease) -> int:
        admitted = self._cell_waiters.get((lease.chat_id, lease.generation), 0)
        waiters = getattr(lease.execution_lock, "_waiters", None) or ()
        return admitted + sum(1 for waiter in waiters if not waiter.done())

    def live_inventory(self) -> list[dict[str, Any]]:
        now = time.monotonic()
        rows = []
        for lease in list(self._leases.values()):
            if lease._closed:
                continue
            current = lease.current_cell
            rows.append({
                "chat_id": lease.chat_id, "generation": lease.generation,
                "state": lease.state, "age_s": max(0.0, now - lease.created_at),
                "idle_s": max(0.0, now - lease.last_used_at),
                "resources": self._lease_resource_status(lease),
                "current_cell": dict(current) if current else None,
                "queued_cells": self._queued_cells(lease),
                "last_cell": self._last_cell(lease.chat_id),
                "last_exit": (
                    dict(self._last_exits[lease.chat_id])
                    if lease.chat_id in self._last_exits else None
                ),
            })
        return rows

    async def release_idle(self, chat_id: str, *, expected_generation: int) -> dict[str, Any]:
        lease = self._leases.get(str(chat_id))
        if lease is None or lease._closed:
            return {"status": "absent"}
        if lease.generation != expected_generation:
            return {"status": "stale"}
        if lease.state not in {"ready", "unhealthy", "close_failed"}:
            return {"status": "busy"}
        checkpoint = await self._close_lease_serialized(
            lease, reason="operator_release", hard=True)
        if lease._closed:
            return {"status": "closed", "checkpoint": checkpoint}
        return {"status": "checkpoint_failed" if checkpoint.get("status") == "failed" else "busy",
                "checkpoint": checkpoint}

    def status(self, chat_id: str) -> dict[str, Any]:
        lease = self._leases.get(str(chat_id))
        if lease is None or lease._closed:
            return {
                "state": "absent",
                "generation": 0,
                "pid": None,
                "runtime_profile": self.runtime_profile.to_dict(),
                **self.continuity.checkpoint_status(str(chat_id)),
                "latest_capsule": self.continuity.compact_latest_capsule(str(chat_id)),
                "latest_auto_restore": self.continuity.durable_auto_restore_outcome(
                    str(chat_id)
                ),
            }
        launcher_pid = int(lease.process.pid) if lease.process is not None else None
        return {
            "state": str(lease.state),
            "generation": int(lease.generation),
            "pid": lease.worker_pid if self.kernel_supervisor else launcher_pid,
            **({"supervisor_pid": launcher_pid} if self.kernel_supervisor else {}),
            "workspace_root": lease.workspace_root,
            "workspace_roots": list(lease.workspace_roots),
            "workspace_revision": int(lease.workspace_revision),
            "workspace_fingerprint": lease.workspace_fingerprint,
            "runtime_profile": lease.runtime_profile.to_dict(),
            "namespace_sync": {
                "performed": int(lease._namespace_sync_count),
                "skipped": int(lease._namespace_sync_skipped),
            },
            "resources": self._lease_resource_status(lease),
            "background_output": {
                "events": len(lease._background_events),
                "retained_bytes": lease._background_bytes,
                "tail": list(lease._background_events[-4:]),
                "latest_at": (
                    lease._background_events[-1].get("received_at")
                    if lease._background_events else None
                ),
            },
            "created_at_monotonic": float(lease.created_at),
            "last_used_at_monotonic": float(lease.last_used_at),
            **self.continuity.checkpoint_status(str(chat_id)),
            "latest_capsule": self.continuity.compact_latest_capsule(str(chat_id)),
            "latest_auto_restore": self.continuity.durable_auto_restore_outcome(str(chat_id)),
        }

    def continuation_context(
        self, chat_id: str, *, current_user_text: str = "", mutation_enabled: bool = False,
    ) -> str:
        """Bounded factual next-turn context; never boots or executes a worker."""
        latest = self.cell_ledger.latest(str(chat_id))
        if latest is None:
            return ''
        outcomes = self.cell_ledger.outcome_snapshot(str(chat_id))
        lease = self._leases.get(str(chat_id))
        live = bool(lease is not None and not lease._closed and lease.process is not None and lease.process.poll() is None)
        state = (f'Live CPython generation {lease.generation}; state {lease.state}.' if live
                 else 'No live CPython worker is currently retained; inspect runtime state before claiming continuity.')
        binding_note = ""
        context = current_run_context()
        if (
            live and lease.state in {"ready", "busy"} and context is not None
            and (context.metadata.get("chat_id") or context.work_scope.chat_id) == chat_id
            and not explicit_workspace_requested(context.work_scope)
        ):
            requested_project = current_project_context(self.app_root)
            binding_note = workspace_binding_notice(lease.workspace_root, requested_project.cwd)
        names = []
        requested = list(dict.fromkeys(
            token for token in re.findall(r'\w+', str(current_user_text)) if token.isidentifier()
        ))
        explicit_continuation = bool(re.search(
            r'^\s*(?:continue|resume)\b|\bfollow[ -]up\b', current_user_text, re.IGNORECASE,
        ))
        if live:
            delta = lease._last_namespace_delta
            recent = list(dict.fromkeys(
                n for field in ('updated', 'retained') for n in delta.get(field, ())
                if isinstance(n, str) and n.isidentifier() and not n.startswith('_')
            ))
            inventory = getattr(lease, '_namespace_inventory', None)
            known = set(inventory if inventory is not None else recent)
            preferred = [name for name in requested if name in known]
            fallback = recent if explicit_continuation or not current_user_text else []
            names = list(dict.fromkeys(preferred + fallback))[:24]
        recovery = (
            'Mutation authoring is ON; toolbelt.promote_helper can validate/publish a reusable helper when useful.'
            if mutation_enabled else
            'Mutation authoring is OFF or frozen. Native tools and ordinary Python remain available; '
             'already activated tools remain usable, with further authoring/revision frozen.'
        )
        outcome_context = ''
        if outcomes.non_ok_count:
            outcome_context = (
                'Durable-chat-scoped cell ledger: '
                f'non-OK cells={outcomes.non_ok_count}; '
                f'latest non-OK={outcomes.latest_non_ok_execution_id} '
                f'(sequence={outcomes.latest_non_ok_sequence}, '
                f'generation={outcomes.latest_non_ok_kernel_generation}, '
                f'status={outcomes.latest_non_ok_status}); '
                f'later cells={outcomes.later_cell_count}. '
                'These execution facts do not establish state loss, unresolved work, or recovery.\n'
            )
        return ('[Host kernel continuation]\n'+state+
                f' Last recorded cell: {latest.execution_id}, generation {latest.kernel_generation}, status {latest.status}.\n'+
                (binding_note + "\n" if binding_note else "") +
                outcome_context+
                ('Recorded namespace names after the last cell (bounded, values omitted): '+', '.join(names)+'.\n' if names else '')+
                'Existing state may belong to earlier tasks; use it only when relevant to this request. '
                + ('This request refers to earlier work; inspect relevant retained objects before claiming continuity. '
                   if explicit_continuation else '') +
                'Prior assistant prose is not execution evidence. Do not recreate missing state and describe it as continuity. '
                'Use toolbelt.describe(...), toolbelt.search(...) and help(proxy) for contracts. Ordinary Python helpers are available. '
                + recovery)

    async def kill_all(self, *, reason: str = "operator_kill_all") -> int:
        leases = [lease for lease in list(self._leases.values()) if not lease._closed]
        for lease in leases:
            await self._close_lease_serialized(
                lease,
                reason=reason,
                hard=True,
            )
        return len(leases)

    async def shutdown(self) -> dict[str, Any]:
        async with self._shutdown_lock:
            return await self._shutdown_owned()

    async def _shutdown_owned(self) -> dict[str, Any]:
        async with self._guard:
            if self._closed:
                return {"ok": True, "failures": []}
            self._shutting_down = True
            current = asyncio.current_task()
            boot_tasks = [
                task for task in self._boot_tasks
                if task is not current and not task.done()
            ]
        for task in boot_tasks:
            task.cancel()
        if boot_tasks:
            await asyncio.gather(*boot_tasks, return_exceptions=True)
        leases = list(self._leases.values())
        results = await asyncio.gather(*(
            self._close_lease_serialized(
                lease,
                reason="backend_shutdown",
                hard=True,
            )
            for lease in leases
        ), return_exceptions=True)
        failures = []
        for lease, result in zip(leases, results):
            if isinstance(result, BaseException):
                failures.append({"chat_id": lease.chat_id, "error": str(result), "error_type": type(result).__name__})
                self._leases[str(lease.chat_id)] = lease
                self.emit("kernel:shutdown_failed", status="error", chat_id=lease.chat_id,
                          error=str(result), error_type=type(result).__name__)
            elif self._leases.get(str(lease.chat_id)) is lease:
                self._leases.pop(str(lease.chat_id), None)
        async with self._guard:
            self._closed = not failures
            self._shutting_down = bool(failures)
            self._boot_tasks.clear()
            if self._closed:
                self._storage_owner.close()
        return {"ok": not failures, "failures": failures}

"""Saved model launch recipes and supervised runtime lifecycle."""

from __future__ import annotations

import asyncio
from collections import deque
from copy import deepcopy
import hashlib
import json
import os
import re
import shlex
import sys
import time
import uuid
from urllib.parse import urlparse

import httpx

from child_environment import filter_environment, is_host_setting
from process_tree import (
    OwnedProcessTree,
    attach_process_and_reap,
    dispose_process_tree,
    settle_process,
)
from model_runtime.platform_store import AtomicJsonStore
from model_runtime.external_runtime import advertised_model_ids
from model_runtime.remote_nodes import node_request_headers
from model_runtime.runtime_catalog import check_credential_name, configure_runtime, runtime_config
from work_fabric.jobs import JobExecutionContext, JobResult, UnknownJobEffect
from work_fabric.models import JobRecord
from work_fabric.scope import WorkScope


_NO_WINDOW = 0x08000000 if sys.platform.startswith("win") else 0
_RUNTIME_DEFAULT_PORT = {"vllm": 8000, "sglang": 30000, "mlx": 8080}
_RUNTIME_IDS = frozenset({"llamacpp", "vllm", "sglang", "mlx", "openai_compatible"})
RUNTIME_RECIPE_LAUNCH_JOB = "inference.runtime.recipe.launch.v1"
_NATIVE_LAUNCH_JOB = "inference.runtime.recipe.launch.native.v1"
_NODE_LAUNCH_SCHEMA = "variant1.python.recipe.node.v1"
_AUTOSTART_SCHEMA = "variant1.python.recipe.autostart.v1"
_STANDALONE_SCHEMA = "variant1.python.recipe.standalone.v1"
_PENDING = ("queued", "leased", "running", "waiting")


def _node_binding(recipe: dict, node: dict) -> str:
    raw = json.dumps([recipe, node], sort_keys=True, separators=(",", ":"), allow_nan=False)
    return hashlib.sha256(raw.encode()).hexdigest()


def _owned_launch(job: JobRecord) -> bool:
    recipe = job.input_manifest.get("recipe")
    return (
        job.kind in {RUNTIME_RECIPE_LAUNCH_JOB, _NATIVE_LAUNCH_JOB}
        and job.owner_kind == "inference_recipe" and bool(job.owner_id)
        and job.scope == WorkScope() and isinstance(recipe, dict)
        and recipe.get("id") == job.owner_id
    )


def _slug(value: str) -> str:
    return re.sub(r"[^a-z0-9_-]+", "-", str(value or "").strip().lower()).strip("-")[:60]


def _port(value, default: int) -> int:
    try:
        return max(1024, min(65535, int(value)))
    except (TypeError, ValueError):
        return default


def _context(value) -> int:
    try:
        return max(2048, min(1_048_576, int(value)))
    except (TypeError, ValueError):
        return 32768


_LOOPBACK_HOSTS = frozenset({"127.0.0.1", "localhost", "::1"})


def _bind_host(value) -> str:
    host = str(value or "127.0.0.1").strip() or "127.0.0.1"
    if host not in _LOOPBACK_HOSTS:
        raise ValueError("recipe bind host must be loopback")
    return host


def _safe_args(value) -> list[str]:
    if not isinstance(value, list):
        return []
    out: list[str] = []
    skip_value = False
    for item in value[:100]:
        text = str(item).strip()
        if not text:
            continue
        if skip_value:
            skip_value = False
            continue
        lowered = text.lower()
        if lowered in {"--host", "--port"}:
            skip_value = True
            continue
        if lowered.startswith("--host=") or lowered.startswith("--port="):
            continue
        out.append(text[:500])
    return out


def _has_reserved_env(value) -> bool:
    return isinstance(value, dict) and any(is_host_setting(str(key).strip()) for key in value)


def _check_env(value) -> None:
    if _has_reserved_env(value):
        raise ValueError("recipe uses a reserved environment name")


def _safe_env(value) -> dict[str, str]:
    _check_env(value)
    if not isinstance(value, dict):
        return {}
    out = {}
    for key, raw in list(value.items())[:50]:
        name = str(key or "").strip()
        if name and name.replace("_", "A").isalnum():
            out[name[:120]] = str(raw or "")[:1000]
    return out


class RuntimeRecipeManager:
    """One-active-model recipe store with observed process ownership."""

    def __init__(
        self,
        data_dir: str,
        installer,
        remote_nodes,
        broadcast,
        *,
        event_sink=None,
    ) -> None:
        path = os.path.join(data_dir, "data", "inference", "recipes.json")
        self.store = AtomicJsonStore(path, {"version": 1, "items": []})
        loaded = self.store.load()
        rows = loaded.get("items") if isinstance(loaded, dict) else []
        self.recipes: list[dict] = [row for row in (rows or []) if isinstance(row, dict)]
        self.installer = installer
        self.remote_nodes = remote_nodes
        self.broadcast = broadcast
        self.event_sink = event_sink
        self.host = None
        self.process: asyncio.subprocess.Process | None = None
        self._process_job: OwnedProcessTree | None = None
        self.active_recipe_id = ""
        self._owned_remote_node: dict | None = None
        self.launching_recipe_id = ""
        self.last_error = ""
        self.started_at = 0.0
        self.logs: deque[dict] = deque(maxlen=500)
        self._reader_task: asyncio.Task | None = None
        self._watcher_task: asyncio.Task | None = None
        self._restart_binding: str | None = None
        self._work = None
        self._launch_job_id = ""
        self._lock = asyncio.Lock()
        self._failures: dict[str, deque[float]] = {}

    def bind_host(self, host) -> None:
        self.host = host

    def bind_work(self, work) -> None:
        if self._work is work:
            return
        if self._work is not None:
            raise RuntimeError("RuntimeRecipeManager is already bound to Work Fabric")
        self._work = work
        work.register_job_handler(
            RUNTIME_RECIPE_LAUNCH_JOB,
            self._work_launch,
            max_concurrency=1,
        )

    def get(self, recipe_id: str) -> dict | None:
        return next((row for row in self.recipes if row.get("id") == recipe_id), None)

    def _pending(self, kind: str) -> list[JobRecord]:
        if self._work is None:
            return []
        return self._work.jobs.list(kind=kind, statuses=_PENDING, limit=2)

    def _pending_launch(self) -> JobRecord | None:
        jobs = self._pending(RUNTIME_RECIPE_LAUNCH_JOB) + self._pending(_NATIVE_LAUNCH_JOB)
        if len(jobs) == 1 and _owned_launch(jobs[0]):
            return jobs[0]
        return None

    def list(self) -> dict:
        process = self.process_status()
        launching = process["launching_recipe_id"]
        return {
            "type": "inference:recipes",
            "active_recipe_id": self.active_recipe_id,
            "launching_recipe_id": launching,
            "launch_job_id": process["launch_job_id"],
            "process": process,
            "items": [
                {
                    **row,
                    **({"environment": {}, "launch_options_redacted": True}
                       if _has_reserved_env(row.get("environment")) else {}),
                    "status": (
                        "starting" if row.get("id") == launching
                        else "running" if row.get("id") == self.active_recipe_id and process.get("ready")
                        else "error" if self._blocked(str(row.get("id") or ""))
                        else "stopped"
                    ),
                    "crash_loop": self._failure_status(str(row.get("id") or "")),
                }
                for row in self.recipes
            ],
        }

    def save(self, value: dict) -> dict:
        if not isinstance(value, dict):
            raise ValueError("recipe must be an object")
        recipe_id = str(value.get("id") or "").strip()
        existing = self.get(recipe_id) if recipe_id else None
        if "autostart" in value and not isinstance(value["autostart"], bool):
            raise ValueError("autostart must be a boolean")
        if existing and value.get("autostart") is False and set(value) <= {"id", "autostart"}:
            row = {**existing, "autostart": False, "updated_at": time.time()}
            row.pop("autostart_binding", None)
            return self._save_recipe(row, existing)
        if (existing and value.get("autostart") is True and "updated_at" in value
                and value["updated_at"] != existing.get("updated_at")):
            raise ValueError("Reload the recipe before enabling automatic launch.")
        if existing and value.get("launch_options_redacted"):
            _check_env(existing.get("environment"))
        runtime_id = str(value.get("runtime_id") or (existing or {}).get("runtime_id") or "llamacpp").strip().lower()
        if runtime_id not in _RUNTIME_IDS:
            raise ValueError("unsupported recipe runtime")
        model = str(value.get("model") or (existing or {}).get("model") or "").strip()[:500]
        model_path = str(value.get("model_path") or (existing or {}).get("model_path") or "").strip()[:1000]
        mmproj_path = str(
            value.get("mmproj_path")
            or (existing or {}).get("mmproj_path")
            or ""
        ).strip()[:1000]
        if not model and not model_path:
            raise ValueError("recipe needs a model ID or local model path")
        name = str(value.get("name") or (existing or {}).get("name") or model or os.path.basename(model_path)).strip()[:120]
        port = _port(value.get("port", (existing or {}).get("port")), _RUNTIME_DEFAULT_PORT.get(runtime_id, 8000))
        endpoint_value = str(value.get("endpoint") or (existing or {}).get("endpoint") or "").strip().rstrip("/")
        endpoint = endpoint_value or f"http://127.0.0.1:{port}"
        parsed = urlparse(endpoint)
        if parsed.scheme not in {"http", "https"} or not parsed.netloc:
            raise ValueError("recipe endpoint must be an http:// or https:// URL")
        if value.get("endpoint") and "port" not in value and parsed.port:
            port = _port(parsed.port, port)
        host_raw = str(value.get("host") or (existing or {}).get("host") or parsed.hostname or "127.0.0.1")[:200]
        host = _bind_host(host_raw) if runtime_id in {"vllm", "sglang", "mlx"} else host_raw
        now = time.time()
        row = {
            "id": recipe_id or f"{_slug(name) or 'recipe'}-{uuid.uuid4().hex[:8]}",
            "name": name,
            "runtime_id": runtime_id,
            "model": model,
            "model_path": model_path,
            "mmproj_path": mmproj_path,
            "model_format": str(value.get("model_format") or (existing or {}).get("model_format") or "")[:80],
            "source_repo": str(value.get("source_repo") or (existing or {}).get("source_repo") or "")[:300],
            "target_id": str(value.get("target_id") or (existing or {}).get("target_id") or "")[:240],
            "node_id": str(value.get("node_id") or (existing or {}).get("node_id") or "")[:120],
            "remote_recipe_id": str(value.get("remote_recipe_id") or (existing or {}).get("remote_recipe_id") or "")[:240],
            "endpoint": endpoint,
            "host": host,
            "port": port,
            "context_size": _context(value.get("context_size", (existing or {}).get("context_size"))),
            "gpu_ids": [int(item) for item in (value.get("gpu_ids") or (existing or {}).get("gpu_ids") or []) if str(item).isdigit()][:32],
            "arguments": _safe_args(value.get("arguments", (existing or {}).get("arguments"))),
            "environment": _safe_env(value.get("environment", (existing or {}).get("environment"))),
            "autostart": bool(value.get("autostart", (existing or {}).get("autostart", False))),
            "restart_on_crash": bool(value.get("restart_on_crash", (existing or {}).get("restart_on_crash", True))),
            "created_at": float((existing or {}).get("created_at") or now),
            "updated_at": now,
        }
        if row["autostart"]:
            binding = self._automatic_binding(row)
            if existing and existing.get("autostart") and binding != existing.get("autostart_binding"):
                raise ValueError("Disable automatic launch before changing its destination.")
            if binding:
                row["autostart_binding"] = binding
        return self._save_recipe(row, existing)

    def _save_recipe(self, row: dict, existing: dict | None) -> dict:
        if existing:
            candidate = [row if item.get("id") == row["id"] else item for item in self.recipes]
        else:
            candidate = [*self.recipes, row]
        self.store.save({"version": 1, "items": candidate})
        self.recipes = candidate
        self._event("info", f"Launch recipe saved: {row.get('name', '')}", {"recipe_id": row["id"]})
        if _has_reserved_env(row.get("environment")):
            return {**row, "environment": {}, "launch_options_redacted": True}
        return row

    def remove(self, recipe_id: str) -> bool:
        if recipe_id in {self.active_recipe_id, self.process_status()["launching_recipe_id"]}:
            raise ValueError("stop the active recipe before removing it")
        before = len(self.recipes)
        candidate = [row for row in self.recipes if row.get("id") != recipe_id]
        changed = before != len(candidate)
        if changed:
            self.store.save({"version": 1, "items": candidate})
            self.recipes = candidate
        return changed

    def _automatic_binding(self, recipe: dict) -> str | None:
        node = self._check_launch_environment(recipe)
        if node is None:
            runtime = recipe["runtime_id"]
            if runtime == "llamacpp":
                return None
            if self.host is None:
                raise RuntimeError("Review automatic launch in the active application.")
            configured = runtime_config(self.host.router.cfg, runtime)
            endpoint = recipe["endpoint"].rstrip("/")
            key = configured["api_key_env"] if configured["endpoint"].rstrip("/") == endpoint else ""
            if (runtime in _RUNTIME_DEFAULT_PORT and not key
                    and urlparse(endpoint).hostname in {"127.0.0.1", "::1", "localhost"}):
                return None
            node = {"endpoint": endpoint, "api_key_env": key}
        choice = {key: value for key, value in recipe.items()
                  if key not in {"name", "updated_at", "autostart_binding"}}
        return _node_binding(choice, node)

    def _check_autostart(self, recipe: dict) -> str | None:
        binding = self._automatic_binding(recipe)
        if recipe.get("autostart") is not True or binding != recipe.get("autostart_binding"):
            raise ValueError("Review the saved destination and re-enable automatic launch.")
        if binding is None and recipe["runtime_id"] != "llamacpp":
            return _node_binding(recipe, {})
        return binding

    def launch_on_startup(self, recipe_id: str) -> dict:
        return self._start_launch(recipe_id, source="autostart")

    def start_launch(self, recipe_id: str) -> dict:
        return self._start_launch(recipe_id, source="user")

    def _start_launch(self, recipe_id: str, *, source: str) -> dict:
        recipe = self.get(recipe_id)
        if not recipe:
            raise ValueError("recipe not found")
        if self._blocked(recipe_id):
            raise RuntimeError("recipe launch is temporarily blocked after repeated failures")
        if self._work is None:
            raise RuntimeError("runtime launch requires Work Fabric")
        if self._pending(RUNTIME_RECIPE_LAUNCH_JOB) or self._pending(_NATIVE_LAUNCH_JOB):
            raise RuntimeError("another recipe launch is already in progress")
        if source == "user":
            job = self._create_launch_job(recipe)
        else:
            job = self._create_launch_job(recipe, source=source)
        self.launching_recipe_id = recipe_id
        self.last_error = ""
        self._launch_job_id = job.job_id
        return {**self.process_status(), "job_id": job.job_id}

    def _check_launch_environment(self, recipe: dict) -> dict | None:
        _check_env(recipe.get("environment"))
        check_credential_name(recipe.get("api_key_env"))
        if recipe.get("node_id"):
            node = self.remote_nodes.get(str(recipe["node_id"]))
            if not node:
                raise ValueError("remote inference node not found")
            if not node.get("enabled", True):
                raise ValueError("remote inference node is disabled")
            check_credential_name(node.get("api_key_env"))
            return dict(node)
        return None

    def _standalone_binding(self, recipe: dict, source: str) -> str:
        context = {"source": source}
        if self.host is not None:
            cfg = self.host.router.cfg
            context.update(
                mode=cfg.get("mode"),
                runtime=(cfg.get("inference") or {}).get("runtime"),
                target=runtime_config(cfg, recipe["runtime_id"]),
            )
        return _node_binding(recipe, context)

    def _create_launch_job(
        self,
        recipe: dict,
        *,
        available_at: float | None = None,
        source: str = "user",
    ):
        if self._work is None:
            raise RuntimeError("runtime launch requires Work Fabric")
        node = self._check_launch_environment(recipe)
        manifest = {"recipe": dict(recipe), "source": str(source or "user")}
        if source == "autostart":
            binding = self._check_autostart(recipe)
            if binding:
                manifest.update(schema=_AUTOSTART_SCHEMA, binding=binding)
        elif node:
            manifest.update(schema=_NODE_LAUNCH_SCHEMA, binding=_node_binding(recipe, node))
        elif recipe["runtime_id"] != "llamacpp":
            manifest.update(schema=_STANDALONE_SCHEMA, binding=self._standalone_binding(recipe, source))
        bound = "binding" in manifest
        return self._work.jobs.create(
            RUNTIME_RECIPE_LAUNCH_JOB,
            owner_kind="inference_recipe",
            owner_id=str(recipe.get("id") or ""),
            scope=WorkScope(),
            input_manifest=manifest,
            max_attempts=1 if bound else 3,
            retry_policy={"on_lease_expiry": "unknown_effect"} if bound else {
                "on_lease_expiry": "retry",
                "base_delay_s": 2.0,
                "max_delay_s": 30.0,
            },
            available_at=available_at,
        )

    async def cancel_launch(self, *, expected_job_id: str = "") -> bool:
        job = self._pending_launch()
        if not job or (expected_job_id and job.job_id != expected_job_id):
            return False
        if job.kind == _NATIVE_LAUNCH_JOB and not expected_job_id:
            return False
        cancelled = self._work.jobs.cancel(
            job.job_id, reason="cancelled by user",
            expected_revision=job.revision if job.kind == _NATIVE_LAUNCH_JOB else None,
        )
        if job.kind == RUNTIME_RECIPE_LAUNCH_JOB:
            self._work.scheduler.cancel_active(job.job_id)
        if cancelled.terminal and job.job_id == self._launch_job_id:
            self.launching_recipe_id = ""
            self._launch_job_id = ""
        return True

    def _review_launch(self, execution: JobExecutionContext, recipe: dict):
        job = execution.job
        if job.attempt > 1:
            raise UnknownJobEffect("An earlier runtime launch could not be confirmed.")
        manifest = job.input_manifest
        source = manifest.get("source")
        if source == "autostart":
            schema = _AUTOSTART_SCHEMA
        elif recipe.get("node_id"):
            schema = _NODE_LAUNCH_SCHEMA
        else:
            schema = _STANDALONE_SCHEMA
        restart = (source == "crash_restart" and schema == _STANDALONE_SCHEMA
                   and recipe["runtime_id"] in _RUNTIME_DEFAULT_PORT)
        if (manifest.get("schema") != schema or (source not in ("user", "autostart") and not restart)
                or job.max_attempts != 1 or not manifest.get("binding")):
            raise RuntimeError("Unverified runtime launch. Review the recipe and launch again.")

        def check():
            if execution.cancellation_requested():
                raise asyncio.CancelledError()
            if schema == _AUTOSTART_SCHEMA:
                binding = self._check_autostart(recipe)
            elif schema == _NODE_LAUNCH_SCHEMA:
                binding = _node_binding(recipe, self._check_launch_environment(recipe))
            else:
                binding = self._standalone_binding(recipe, source)
            if self.get(job.owner_id) != recipe or binding != manifest["binding"]:
                raise RuntimeError("The recipe or its destination changed. Review before launching again.")

        check()
        return check

    async def _work_launch(self, execution: JobExecutionContext) -> JobResult:
        job = execution.job
        try:
            if job.kind != RUNTIME_RECIPE_LAUNCH_JOB or not _owned_launch(job):
                raise RuntimeError("Invalid runtime launch ownership")
            recipe = dict(job.input_manifest["recipe"])
            bound = bool(recipe.get("node_id")) or recipe.get("runtime_id") != "llamacpp"
            if (not recipe.get("name") or recipe.get("runtime_id") not in _RUNTIME_IDS
                    or ("schema" in job.input_manifest and not bound)):
                raise RuntimeError("Incompatible runtime launch manifest")
            check = self._review_launch(execution, recipe) if bound else None
            self.launching_recipe_id = job.owner_id
            self._launch_job_id = job.job_id
            await asyncio.to_thread(execution.progress, {
                "phase": "launching",
                "recipe_id": job.owner_id,
            })
            endpoint = await self._launch(recipe, check_node=check)
            return JobResult(progress={
                "phase": "ready",
                "recipe_id": job.owner_id,
                "endpoint": endpoint,
            })
        finally:
            if self._launch_job_id == job.job_id:
                self.launching_recipe_id = ""
                self._launch_job_id = ""

    async def _launch(self, recipe: dict, *, check_node=None) -> str:
        recipe_id = str(recipe["id"])
        try:
            self._event("info", f"Launching {recipe['name']}", {"recipe_id": recipe_id})
            await self._broadcast_state()
            if check_node is not None:
                return await self._launch_owned(recipe, check_node=check_node)
            return await self._launch_owned(recipe)
        finally:
            if self.launching_recipe_id == recipe_id:
                self.launching_recipe_id = ""
                self._launch_job_id = ""
            await self._broadcast_state()

    async def _launch_owned(self, recipe: dict, *, check_node=None) -> str:
        recipe_id = str(recipe["id"])
        async with self._lock:
            node = self._check_launch_environment(recipe)
            if check_node is not None:
                check_node()
            prior = self.get(self.active_recipe_id) if self.active_recipe_id else None
            prior_started = self.started_at
            try:
                await self._evict_unlocked(clear_adapter=False)
                guard = {"check_node": check_node} if check_node is not None else {}
                if check_node is not None:
                    check_node()
                if node:
                    model = str(recipe.get("model") or recipe.get("source_repo") or "")
                    if not model:
                        raise ValueError("A remote recipe needs its served model ID")
                    await self._begin_remote_launch(node, str(recipe.get("remote_recipe_id") or recipe_id), **guard)
                    if check_node is not None:
                        check_node()
                    recipe = {**recipe, "endpoint": node["base_url"], "api_key_env": node.get("api_key_env", "")}
                    if not await self._wait_ready(recipe["endpoint"], timeout=180.0,
                                                  headers=node_request_headers(node), model=model, **guard):
                        raise RuntimeError(f"remote runtime did not become ready at {recipe['endpoint']}")
                    await self._attach_recipe(recipe, **guard)
                    self.active_recipe_id = recipe_id
                    self.started_at = time.time()
                    self._event("ok", f"Remote runtime ready: {recipe['name']}", {"recipe_id": recipe_id})
                    return recipe["endpoint"]
                elif recipe["runtime_id"] == "llamacpp":
                    await self._launch_llamacpp(recipe)
                    self.active_recipe_id = recipe_id
                    self.started_at = time.time()
                    self._event("ok", f"Runtime ready: {recipe['name']}", {"recipe_id": recipe_id})
                    return recipe["endpoint"]
                elif recipe["runtime_id"] == "openai_compatible":
                    await self._attach_recipe(recipe, **guard)
                    self.active_recipe_id = recipe_id
                    self.started_at = time.time()
                    self._event("ok", f"Runtime attached: {recipe['name']}", {"recipe_id": recipe_id})
                    return recipe["endpoint"]
                else:
                    target = self._resolve_target(recipe)
                    command, env = self._command(recipe, target)
                    self._log("launch", "$ " + " ".join(shlex.quote(part) for part in command))
                    self.process = await asyncio.create_subprocess_exec(
                        *command,
                        stdout=asyncio.subprocess.PIPE,
                        stderr=asyncio.subprocess.STDOUT,
                        env=env,
                        creationflags=_NO_WINDOW,
                        start_new_session=os.name != "nt",
                    )
                    try:
                        self._process_job = await attach_process_and_reap(
                            self._process_job, self.process
                        )
                    except BaseException:
                        self.process = None
                        raise
                    self._reader_task = asyncio.create_task(self._read_logs(self.process, recipe_id))
                    self._watcher_task = asyncio.create_task(
                        self._watch_process(self.process, recipe_id),
                        name=f"inference-watch:{recipe_id}",
                    )
                    if not await self._wait_ready(recipe["endpoint"], timeout=300.0, **guard):
                        code = self.process.returncode if self.process else None
                        raise RuntimeError(f"runtime did not become ready at {recipe['endpoint']} (exit={code})")
                    await self._attach_recipe(recipe, **guard)
                    self._restart_binding = self._standalone_binding(recipe, "crash_restart")
                    self.active_recipe_id = recipe_id
                    self.started_at = time.time()
                    self._event("ok", f"Runtime ready: {recipe['name']}", {"recipe_id": recipe_id})
                    return recipe["endpoint"]
            except asyncio.CancelledError:
                self._event("info", f"Launch cancelled: {recipe['name']}", {"recipe_id": recipe_id})
                await self._evict_unlocked(clear_adapter=True)
                raise
            except Exception as exc:
                self.last_error = str(exc)[:500]
                self._record_failure(recipe_id)
                self._log("error", self.last_error)
                self._event("error", f"Launch failed for {recipe['name']}: {exc}", {"recipe_id": recipe_id})
                await self._evict_unlocked(clear_adapter=True)
                raise
            finally:
                if not self.active_recipe_id and self._loaded_native_recipe(prior):
                    self.active_recipe_id, self.started_at = prior["id"], prior_started

    def _loaded_native_recipe(self, recipe: dict | None) -> bool:
        if not recipe or recipe.get("node_id") or recipe["runtime_id"] != "llamacpp" or self.host is None:
            return False
        router = self.host.router
        engine = router.engine
        loaded = str(getattr(engine, "model", "") or "")
        return bool(router.inference_runtime_id == "llamacpp" and engine.ready and loaded
                    and os.path.normcase(os.path.realpath(loaded)) == os.path.normcase(os.path.realpath(recipe["model_path"])))

    async def _begin_remote_launch(self, node: dict, remote_recipe_id: str, *, check_node=None) -> None:
        async def submit():
            if check_node is not None:
                check_node()
            try:
                await self.remote_nodes.launch_node(node, remote_recipe_id)
            except httpx.TransportError:
                raise UnknownJobEffect("Remote launch outcome is unconfirmed. Check the controller.") from None

        task = asyncio.create_task(submit())
        stopped = None
        while not task.done():
            try:
                await asyncio.wait({task})
            except asyncio.CancelledError as exc:
                stopped = exc
        try:
            task.result()
            self._owned_remote_node = node
        finally:
            if stopped is not None:
                raise stopped

    async def _launch_llamacpp(self, recipe: dict) -> None:
        if self.host is None:
            raise RuntimeError("recipe manager is not bound to the application host")
        from model_runtime import engine_manager
        if self.host.router.inference_runtime_id != "llamacpp":
            await engine_manager.switch_inference_runtime(self.host.router, "llamacpp")
        path = str(recipe.get("model_path") or "")
        if not path or not os.path.isfile(path):
            raise RuntimeError("GGUF recipe model file is not installed")
        mmproj_path = str(recipe.get("mmproj_path") or "").strip()
        if mmproj_path and not os.path.isfile(mmproj_path):
            raise RuntimeError("GGUF recipe vision projector is not installed")
        if not mmproj_path:
            projector = engine_manager.find_mmproj(
                os.path.dirname(path), os.path.basename(path)
            )
            if projector:
                mmproj_path = os.path.join(os.path.dirname(path), projector)
        outcome = await self.host.require_runtime().models.restart_engine(path, mmproj_path)
        if outcome != "switched":
            raise RuntimeError(f"GGUF model switch did not complete ({outcome})")

    async def _attach_recipe(self, recipe: dict, *, check_node=None) -> None:
        if self.host is None:
            raise RuntimeError("recipe manager is not bound to the application host")
        runtime_id = str(recipe["runtime_id"])
        if recipe.get("node_id") and runtime_id == "llamacpp":
            runtime_id = "openai_compatible"
        router = self.host.router
        profile, active = router.cfg, router.engine
        prior = runtime_config(profile, runtime_id)

        def selection():
            inference = profile.get("inference", {})
            return profile.get("mode"), inference.get("runtime"), inference.get("runtimes", {}).get(runtime_id)

        origin = deepcopy(selection())
        owner = self._owned_remote_node if recipe.get("node_id") else None
        node = dict(owner) if owner else None
        updates = {
            "endpoint": recipe["endpoint"],
            "model": recipe.get("model") or recipe.get("source_repo"),
            "context_size": recipe.get("context_size") or 32768,
        }
        if "api_key_env" in recipe or prior["endpoint"].rstrip("/") != recipe["endpoint"].rstrip("/"):
            updates["api_key_env"] = recipe.get("api_key_env", "")
        staged = {}
        if recipe.get("node_id"):
            if (not node or not node.get("enabled", True) or node.get("id") != recipe["node_id"]
                    or node.get("base_url") != updates["endpoint"]
                    or node.get("api_key_env", "") != updates.get("api_key_env", "")):
                raise ValueError("recipe does not match the acknowledged remote node")
        else:
            staged = {"inference": {"runtimes": {runtime_id: prior}}}
        target = configure_runtime(staged, runtime_id, updates)
        if not target["endpoint"] or not target["model"]:
            raise ValueError("configure an endpoint and served model before selecting this runtime")
        if node and (target["endpoint"] != node["base_url"]
                     or target["api_key_env"] != node.get("api_key_env", "")):
            raise ValueError("runtime configuration changed the acknowledged remote node")

        def checked_recipe():
            if check_node is not None:
                check_node()
            if asyncio.current_task().cancelling():
                raise asyncio.CancelledError()
            if (self.host.router is not router or router.cfg is not profile
                    or router.engine is not active or selection() != origin):
                raise RuntimeError("inference selection changed during launch")
            if node and (self._owned_remote_node is not owner or owner != node):
                raise RuntimeError("remote node changed during launch")
            return target.copy()

        from model_runtime import engine_manager
        await engine_manager._switch_runtime(router, runtime_id, checked_recipe=checked_recipe)

    def _resolve_target(self, recipe: dict) -> dict:
        target_id = str(recipe.get("target_id") or "")
        target = self.installer.target(target_id) if target_id else self.installer.recommended_target(str(recipe["runtime_id"]))
        if not target or not target.get("available"):
            raise RuntimeError(f"no available target for {recipe['runtime_id']}")
        if not target.get("installed"):
            raise RuntimeError(f"{target['label']} is not installed; install it in Settings first")
        if target.get("kind") == "container":
            raise RuntimeError("container targets need a user-selected image/GPU policy; attach its endpoint or choose another target")
        return target

    def _command(self, recipe: dict, target: dict) -> tuple[list[str], dict[str, str]]:
        runtime_id = str(recipe["runtime_id"])
        model = str(recipe.get("model_path") or recipe.get("model") or recipe.get("source_repo") or "")
        host = _bind_host(recipe.get("host"))
        port = int(recipe["port"])
        extras = _safe_args(recipe.get("arguments"))
        if runtime_id == "vllm":
            inner = [target["python"], "-m", "vllm.entrypoints.openai.api_server", "--model", model, "--host", host, "--port", str(port)]
        elif runtime_id == "sglang":
            inner = [target["python"], "-m", "sglang.launch_server", "--model-path", model, "--host", host, "--port", str(port)]
        elif runtime_id == "mlx":
            inner = [target["python"], "-m", "mlx_lm.server", "--model", model, "--host", host, "--port", str(port)]
        else:
            raise RuntimeError(f"runtime {runtime_id} is attach-only")
        inner.extend(extras)
        overrides = _safe_env(recipe.get("environment"))
        environment = {**filter_environment(os.environ), **overrides}
        gpu_ids = recipe.get("gpu_ids") or []
        if gpu_ids:
            environment["CUDA_VISIBLE_DEVICES"] = ",".join(str(item) for item in gpu_ids)
        if target["kind"] == "managed_wsl":
            exports = []
            for key, value in overrides.items():
                exports.append(f"export {key}={shlex.quote(value)}")
            if gpu_ids:
                exports.append(f"export CUDA_VISIBLE_DEVICES={shlex.quote(','.join(str(item) for item in gpu_ids))}")
            script = "; ".join([*exports, shlex.join(inner)])
            return [target["executable"], "-d", target["distro"], "--", "bash", "-lc", script], environment
        return inner, environment

    async def _read_logs(self, process: asyncio.subprocess.Process, recipe_id: str) -> None:
        if process.stdout is None:
            return
        try:
            async for raw in process.stdout:
                self._log("runtime", raw.decode("utf-8", errors="replace").rstrip(), recipe_id=recipe_id)
                await self._broadcast_logs()
        except asyncio.CancelledError:
            return

    async def _watch_process(self, process: asyncio.subprocess.Process, recipe_id: str) -> None:
        try:
            code = await process.wait()
        except asyncio.CancelledError:
            return
        async with self._lock:
            if self.process is not process:
                return
            if self.active_recipe_id != recipe_id:
                return
            owner, self._process_job = self._process_job, None
            if owner is not None:
                dispose_process_tree(owner, terminate=False)
            self.process = None
            self.active_recipe_id = ""
            self.started_at = 0.0
            self.last_error = f"runtime process exited with code {code}"
            self._record_failure(recipe_id)
            self._log("error", self.last_error, recipe_id=recipe_id)
            self._event("error", self.last_error, {"recipe_id": recipe_id})
            self._schedule_restart(recipe_id)
        await self._broadcast_state()

    def _schedule_restart(self, recipe_id: str) -> None:
        expected, self._restart_binding = self._restart_binding, None
        recipe = self.get(recipe_id)
        if (not recipe or recipe.get("node_id") or not recipe.get("restart_on_crash", True)
                or _has_reserved_env(recipe.get("environment")) or self._blocked(recipe_id)):
            if self._blocked(recipe_id):
                self._event("error", "Automatic restart stopped by the crash-loop gate", {"recipe_id": recipe_id})
            return
        if self._work is None:
            return
        if self._pending(RUNTIME_RECIPE_LAUNCH_JOB) or self._pending(_NATIVE_LAUNCH_JOB):
            return
        if (not expected or recipe.get("runtime_id") not in _RUNTIME_DEFAULT_PORT
                or expected != self._standalone_binding(recipe, "crash_restart")):
            self._event("info", "Launch settings changed. Review before restarting.", {"recipe_id": recipe_id})
            return
        failures = self._failure_status(recipe_id)["failures"]
        delay = min(8.0, float(2 ** max(0, failures - 1)))
        self._log(
            "supervisor",
            f"Restarting after crash in {delay:.0f}s",
            recipe_id=recipe_id,
        )
        self._create_launch_job(
            recipe,
            available_at=time.time() + delay,
            source="crash_restart",
        )

    async def _wait_ready(self, endpoint: str, timeout: float, *, headers: dict | None = None,
                          model: str = "", check_node=None) -> bool:
        deadline = asyncio.get_event_loop().time() + timeout
        async with httpx.AsyncClient(timeout=3.0, trust_env=False, headers=headers) as client:
            while asyncio.get_event_loop().time() < deadline:
                if check_node is not None:
                    check_node()
                if self.process is not None and self.process.returncode is not None:
                    return False
                try:
                    response = await client.get(f"{endpoint.rstrip('/')}/v1/models")
                    if response.status_code == 200 and (not model or model in advertised_model_ids(response.json())):
                        return True
                except Exception:
                    pass
                await asyncio.sleep(.5)
        return False

    async def evict(self) -> None:
        await self.cancel_launch()
        async with self._lock:
            await self._evict_unlocked(clear_adapter=True)
        await self._broadcast_state()

    async def restart(self) -> dict:
        recipe_id = self.active_recipe_id
        if not recipe_id:
            raise RuntimeError("no active recipe")
        if self._pending(_NATIVE_LAUNCH_JOB):
            raise RuntimeError("another recipe launch is already in progress")
        await self.evict()
        return self.start_launch(recipe_id)

    async def _evict_unlocked(self, *, clear_adapter: bool) -> None:
        recipe_id = self.active_recipe_id
        if self._owned_remote_node is not None:
            try:
                await self.remote_nodes.evict_node(self._owned_remote_node)
            except Exception as exc:
                self._log("error", f"remote eviction warning: {exc}")
                raise
            self._owned_remote_node = None
        process = self.process
        self.process = None
        owner, self._process_job = self._process_job, None
        if process is not None and process.returncode is None:
            if owner is not None:
                dispose_process_tree(owner, terminate=True)
            else:
                try:
                    process.terminate()
                except ProcessLookupError:
                    pass
            if not await settle_process(process, timeout_s=10.0):
                try:
                    process.kill()
                except ProcessLookupError:
                    pass
                await settle_process(process, timeout_s=5.0)
        elif owner is not None:
            dispose_process_tree(owner, terminate=False)
        if self._reader_task:
            self._reader_task.cancel()
            await asyncio.gather(self._reader_task, return_exceptions=True)
            self._reader_task = None
        watcher = self._watcher_task
        self._watcher_task = None
        self._restart_binding = None
        if watcher and watcher is not asyncio.current_task() and not watcher.done():
            watcher.cancel()
            await asyncio.gather(watcher, return_exceptions=True)
        if clear_adapter and self.host is not None and recipe_id:
            engine = self.host.router.engine
            if self.host.router.inference_runtime_id != "llamacpp":
                try:
                    await engine.stop()
                except Exception:
                    pass
        if recipe_id:
            self._event("info", "Runtime evicted", {"recipe_id": recipe_id})
        self.active_recipe_id = ""
        self.started_at = 0.0

    async def shutdown(self) -> None:
        await self.cancel_launch()
        await self.evict()

    def _poll_process(self) -> None:
        if self.process is not None and self.process.returncode is not None:
            if not self.active_recipe_id:
                return
            code = self.process.returncode
            recipe_id = self.active_recipe_id
            owner, self._process_job = self._process_job, None
            if owner is not None:
                dispose_process_tree(owner, terminate=False)
            self.process = None
            self.active_recipe_id = ""
            self.started_at = 0.0
            self.last_error = f"runtime process exited with code {code}"
            if recipe_id:
                self._record_failure(recipe_id)
                self._event("error", self.last_error, {"recipe_id": recipe_id})
                self._schedule_restart(recipe_id)

    def process_status(self) -> dict:
        self._poll_process()
        process = self.process
        recipe = self.get(self.active_recipe_id) if self.active_recipe_id else None
        native = self._pending(_NATIVE_LAUNCH_JOB) if not self._launch_job_id else []
        pending = native[0] if len(native) == 1 and _owned_launch(native[0]) else None
        return {
            "ready": bool(self.active_recipe_id and (process is None or process.returncode is None)),
            "pid": process.pid if process is not None else None,
            "recipe_id": self.active_recipe_id,
            "recipe_name": recipe.get("name", "") if recipe else "",
            "runtime_id": recipe.get("runtime_id", "") if recipe else "",
            "model": (recipe.get("model") or recipe.get("model_path") or "") if recipe else "",
            "endpoint": recipe.get("endpoint", "") if recipe else "",
            "started_at": self.started_at,
            "uptime_s": round(max(0.0, time.time() - self.started_at), 1) if self.started_at else 0.0,
            "launching_recipe_id": pending.owner_id if pending else self.launching_recipe_id,
            "launch_job_id": pending.job_id if pending else self._launch_job_id,
            "last_error": self.last_error,
        }

    def logs_snapshot(self, limit: int = 200) -> dict:
        return {"type": "inference:logs", "items": list(self.logs)[-max(1, min(500, int(limit))):]}

    def _log(self, source: str, line: str, *, recipe_id: str = "") -> None:
        text = str(line or "").rstrip()
        if not text:
            return
        self.logs.append({"ts": time.time(), "source": source, "recipe_id": recipe_id, "line": text[:1600]})

    async def _broadcast_logs(self) -> None:
        try:
            await self.broadcast(self.logs_snapshot(80))
        except Exception:
            pass

    async def _broadcast_state(self) -> None:
        try:
            await self.broadcast(self.list())
        except Exception:
            pass

    def _record_failure(self, recipe_id: str) -> None:
        now = time.time()
        failures = self._failures.setdefault(recipe_id, deque(maxlen=8))
        failures.append(now)
        while failures and failures[0] < now - 300:
            failures.popleft()

    def _blocked(self, recipe_id: str) -> bool:
        failures = self._failures.get(recipe_id) or ()
        return len([stamp for stamp in failures if stamp >= time.time() - 300]) >= 3

    def _failure_status(self, recipe_id: str) -> dict:
        failures = [stamp for stamp in (self._failures.get(recipe_id) or ()) if stamp >= time.time() - 300]
        return {"failures": len(failures), "blocked": len(failures) >= 3, "window_s": 300}

    def _event(self, level: str, message: str, metadata: dict | None = None) -> None:
        if self.event_sink:
            self.event_sink("runtime", level, message, metadata)


__all__ = ["RUNTIME_RECIPE_LAUNCH_JOB", "RuntimeRecipeManager"]

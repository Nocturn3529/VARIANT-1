from __future__ import annotations

import hashlib
import json

from model_runtime.llama_runtime_pins import LLAMA_TAG
from work_fabric.scope import WorkScope


STALE = "The runtime selection changed. Review Local models and request installation again."
TARGET = "managed-binary:llamacpp"


def _digest(values) -> str:
    data = json.dumps(values, sort_keys=True, separators=(",", ":"), allow_nan=False)
    return hashlib.sha256(data.encode()).hexdigest()


def settings_key(cfg: dict) -> str:
    local = cfg.get("local", {})
    inference = cfg.get("inference", {})
    if not isinstance(local, dict) or not isinstance(inference, dict):
        raise RuntimeError(STALE)
    runtime = inference.get("runtime", "llamacpp")
    options = inference.get("runtimes", {})
    if not isinstance(runtime, str) or not isinstance(options, dict):
        raise RuntimeError(STALE)
    return _digest([local, runtime, options.get(runtime)])


def current_selection(router) -> str:
    if router is None:
        return ""
    key = settings_key(router.cfg)
    path = getattr(router, "config_path", None)
    if path:
        from llm_router_config import check_install_selection

        check_install_selection(path, router._config_baseline, key)
    return key


def _proof(router, manifest: dict) -> str:
    engine = getattr(router, "engine", None)
    fields = ("runtime_id", "binary", "backend", "model", "mmproj", "running_binary")
    return _digest([
        [manifest[k] for k in ("runtime_id", "target_id", "operation", "tag", "backend")],
        current_selection(router),
        [str(getattr(engine, k, "") or "") for k in fields],
        getattr(getattr(engine, "proc", None), "pid", None),
    ])


def bind(router, manifest: dict, target: dict) -> None:
    if manifest["runtime_id"] != "llamacpp":
        return
    if target.get("id") != TARGET or target.get("tag", LLAMA_TAG) != LLAMA_TAG:
        raise RuntimeError(STALE)
    manifest["tag"] = LLAMA_TAG
    backend = manifest["backend"].strip().lower()
    if backend == "auto":
        backend = target.get("recommended_backend", "auto")
    if backend not in ("auto", "cpu", "cuda", "metal", "vulkan"):
        raise ValueError("Unknown llama.cpp backend")
    manifest["backend"] = backend
    manifest["selection"] = _proof(router, manifest)


def require_assignment(record, kind: str, runtimes) -> None:
    plan = record.input_manifest
    if (record.kind != kind or record.attempt != 1 or record.status != "running" or record.owner_kind != "inference_runtime"
            or not record.owner_id or record.scope != WorkScope()
            or not isinstance(plan, dict) or record.owner_id != plan.get("target_id")
            or plan.get("runtime_id") not in runtimes
            or plan.get("operation") not in ("install", "update", "repair", "uninstall")):
        raise RuntimeError("The installation request does not match its owner.")
    if plan["runtime_id"] == "llamacpp" and (
        record.owner_id != TARGET or plan["operation"] == "uninstall"
        or plan.get("tag", LLAMA_TAG) != LLAMA_TAG
        or plan.get("backend") not in ("auto", "cpu", "cuda", "metal", "vulkan")
    ):
        raise RuntimeError(STALE)


def require_selection(router, plan: dict) -> None:
    if plan["runtime_id"] != "llamacpp":
        return
    if "selection" not in plan:
        if router is None:
            return
        raise RuntimeError("This older request cannot confirm the local engine. "
                           "Review Local models and request installation again.")
    if not plan.get("tag") or plan["selection"] != _proof(router, plan):
        raise RuntimeError(STALE)


def require_target(plan: dict, target: dict | None) -> None:
    default = LLAMA_TAG if plan["runtime_id"] == "llamacpp" else ""
    if (not target or target.get("manageable") is not True
            or target.get("runtime_id") != plan["runtime_id"]
            or target.get("id") != plan["target_id"]
            or (target.get("tag") and "tag" not in plan)
            or target.get("tag", default) != plan.get("tag", default)):
        raise RuntimeError("The selected installation target is no longer available.")

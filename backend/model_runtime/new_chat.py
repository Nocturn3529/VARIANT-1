from __future__ import annotations

import os

from model_runtime.context import model_route_support_coordinates, normalize_model_route
from model_runtime.opencode_console import ConsoleError
from session_catalog.profiles import ACTION_SURFACE
from session_catalog.support import UnsupportedModelRoute


def local_default_model(router) -> str:
    model = normalize_model_route(router, mode="local")["model"]
    if not model:
        return ""
    if getattr(router, "engine_ready", False):
        return model
    if getattr(router, "inference_runtime_id", "") != "llamacpp":
        return model
    binary = getattr(router.engine, "binary", "")
    return model if binary and os.path.isfile(binary) and os.path.isfile(model) else ""


def _connected_default(router) -> dict | None:
    registry = getattr(router, "provider_registry", None)
    matrix = getattr(router, "_support_matrix", None)
    if registry is None or matrix is None:
        return None
    cloud = router.cfg.get("cloud") or {}
    names = [router.cloud_provider, *router.get_fallback_chain(),
             *(cloud.get("oauth") or {}), *(profile.name for profile in registry.list())]
    for name in dict.fromkeys(names):
        provider = registry.get(name)
        if not provider:
            continue
        try:
            connected = router.has_oauth(name)
        except ConsoleError:
            continue
        if not connected:
            if provider.auth_style == "optional" or router.oauth_required_for_route(name):
                continue
            if not (any(row.get("enabled", True) for row in router.credential_pools.records(name))
                    or any(os.environ.get(key) for key in provider.env_vars)):
                continue
            if not router.has_cloud_key(name):
                continue
        candidates = [router.get_cloud_model(name)]
        if name == "opencode-go":
            workspace = (cloud.get("oauth") or {}).get(name) or {}
            allowed = workspace.get("console_models") or {}
            if workspace.get("console_profile"):
                if not isinstance(allowed, dict):
                    continue
                candidates = [model for model in candidates if model in allowed]
                candidates.extend(model for model in allowed if "contributor" not in model.casefold())
        for model in dict.fromkeys(candidates):
            if not isinstance(model, str) or not model.strip() or not model.isprintable() or len(model) > 300:
                continue
            if name == "hermes" and router.nous_model_available(model) is False:
                continue
            route = normalize_model_route(router, mode="cloud", provider=name, model=model)
            try:
                matrix.validate(profile=ACTION_SURFACE, **model_route_support_coordinates(router, route))
            except UnsupportedModelRoute:
                continue
            return route
    return None


def _unconfigured_local(router) -> bool:
    settings = getattr(router, "cfg", {})
    if not isinstance(settings, dict):
        return False
    local = settings.get("local", {})
    inference = settings.get("inference", {})
    if not isinstance(local, dict) or not isinstance(inference, dict):
        return False
    runtime = inference.get("runtime", "llamacpp")
    runtimes = inference.get("runtimes", {})
    return (
        local.get("autostart", True) is True
        and local.get("model", "") == local.get("mmproj", "") == ""
        and isinstance(runtime, str) and runtime.lower() == "llamacpp"
        and isinstance(runtimes, dict) and runtimes.get("llamacpp", {}) == {}
        and getattr(router, "inference_runtime_id", "llamacpp") == "llamacpp"
    )


def new_chat_default(router) -> tuple[dict, str]:
    configured = normalize_model_route(router)
    if configured["mode"] == "local" and _unconfigured_local(router) and not local_default_model(router):
        connected = _connected_default(router)
        if connected:
            return connected, "fallback"
    return configured, "configured"

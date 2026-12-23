"""User Settings projection over the canonical provider recovery policy."""
from __future__ import annotations

import threading

from model_runtime import recovery_authority
from model_runtime.provider_recovery import PROFILES, normalize_recovery_config

_LOCK = threading.RLock()
_FIELDS = {"enabled", "max_attempts", "max_wait_seconds", "fallback_routes", "auxiliary_routes"}


class SettingsConflict(ValueError):
    pass


class SettingsValidation(ValueError):
    pass


def _snapshot(router):
    config = normalize_recovery_config(router.provider_recovery_policy())
    result = {"config": config, "revision": recovery_authority.digest(config), "profiles": sorted(PROFILES)}
    if hasattr(router, "cfg"):
        result["revision"] = recovery_authority.revision(router, config)
        result["activation"] = recovery_authority.status(router, config)
        if result["activation"] != "automatic":
            config["enabled"] = False
    return result


def snapshot(router):
    with _LOCK:
        return _snapshot(router)


def save(router, message):
    with _LOCK:
        current = _snapshot(router)
        if message.get("expected_revision") != current["revision"]:
            raise SettingsConflict("Routing settings changed. Refresh before saving your draft.")
        raw = message.get("config")
        if not isinstance(raw, dict) or set(raw) - _FIELDS:
            raise SettingsValidation("Use the supported routing policy fields only.")
        try:
            normalized = normalize_recovery_config(raw)
        except ValueError as exc:
            raise SettingsValidation(str(exc)) from exc
        routes = normalized["fallback_routes"] + [route for chain in normalized["auxiliary_routes"].values() for route in chain]
        clearing = not normalized["enabled"] and normalized == current["config"]
        if clearing:
            routes.clear()
        for route in routes:
            if route["mode"] == "cloud" and router.provider_profile(route["provider"]) is None:
                raise SettingsValidation("A routing chain names an unavailable provider. Choose a supported provider.")
            if "reasoning_effort" in route:
                efforts = router.reasoning_efforts(route["provider"], route["model"]) if route["mode"] == "cloud" else ()
                if route["reasoning_effort"] not in efforts:
                    raise SettingsValidation("A route's reasoning effort is unsupported. Choose a declared effort or inherit the route default.")
            if "reasoning_enabled" in route:
                options = router.model_reasoning_options(route["provider"], route["model"])
                if route["mode"] != "cloud" or not options.get("reasoning_toggle"):
                    raise SettingsValidation("This model does not offer a reasoning switch.")
        try:
            router.configure_provider_recovery(normalized)
        except ValueError as exc:
            raise SettingsValidation(recovery_authority.REVIEW) from exc
        return _snapshot(router)

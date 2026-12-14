from __future__ import annotations

from contextlib import contextmanager
from contextvars import ContextVar
import hashlib
import json
from uuid import uuid4

from model_providers import custom_authority


FIELD = "provider_recovery_authority"
MANUAL = "native-manual-v1"
REVIEW = "Review the saved recovery destinations and save routing again before automatic use."
_CURRENT = ContextVar("variant1_recovery_approval", default=None)


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def _pick(row, *names):
    return {name: row[name] for name in names if name in row}


def _settings(cfg, providers, local):
    cloud = cfg.get("cloud") or {}
    result = {}
    if local:
        selection = cfg.get("inference") or {}
        runtime = selection.get("runtime", "llamacpp")
        result["local"] = [
            runtime,
            (selection.get("runtimes") or {}).get(runtime),
            _pick(cfg.get("local") or {}, "host", "port", "model", "mmproj", "binary", "autostart")
            if runtime == "llamacpp" else None,
        ]
    for provider in providers:
        rows = (cloud.get("credential_pools") or {}).get(provider) or []
        oauth = (cloud.get("oauth") or {}).get(provider) or {}
        result["cloud/" + provider] = [
            (cloud.get("provider_options") or {}).get(provider),
            [r for r in cloud.get("custom_endpoints") or [] if isinstance(r, dict) and r.get("id") == provider],
            [_pick(r, "id", "enabled", "source", "base_url") for r in rows],
            bool((cloud.get("keys") or {}).get(provider)),
            _pick(oauth, "account_id", "auth_flow", "console_profile", "issuer", "client_id", "region"),
            cloud.get("xai_credential_policy") if provider == "xai" else None,
        ]
    return result


def _local(router):
    engine = router.engine
    runtime = router.inference_runtime_id
    owned = runtime == "llamacpp" and getattr(engine, "autostart", False)
    base = (engine.host, engine._wanted_port) if owned else engine.base_url
    return [runtime, base, engine.request_adapter, engine.model, engine.mmproj,
            getattr(engine, "api_model", ""), getattr(engine, "api_key_env", ""), owned]


def _cloud(router, name):
    profile = router.provider_profile(name)
    if profile is None:
        return None
    return [profile.name, profile.api_style, profile.wire_transport, profile.wire_model_rules,
            profile.base_url, router.provider_base_url(name), router.provider_registry.origin(name).get("kind")]


def _choices(policy):
    routes = list(policy["fallback_routes"])
    for chain in policy["auxiliary_routes"].values():
        routes.extend(chain)
    return {r["provider"] for r in routes if r["mode"] == "cloud"}, any(r["mode"] == "local" for r in routes)


def _binding(router, policy):
    providers, local = _choices(policy)
    names = sorted({router._kn(name) for name in providers})
    for provider in names:
        if provider.startswith("custom-"):
            custom_authority.profile_target(router, provider)
    return digest([policy, _settings(router.cfg, names, local), _local(router) if local else None,
                   [_cloud(router, name) for name in names]])


def approval(router, policy):
    if not policy["enabled"]:
        return ""
    try:
        return f"python-v1.{uuid4().hex}.{_binding(router, policy)}"
    except (AttributeError, TypeError, KeyError, ValueError) as exc:
        raise ValueError(REVIEW) from exc


def status(router, policy):
    if not policy["enabled"]:
        return "disabled"
    stamp = router.cfg.get(FIELD)
    if stamp == MANUAL:
        return "manual"
    if not isinstance(stamp, str) or not stamp.startswith("python-v1."):
        return "unverified"
    try:
        parts = stamp.split(".")
        if (len(parts) == 3 and len(parts[1]) == 32 and parts[2] == _binding(router, policy)
                and policy == router.provider_recovery_policy()):
            return "automatic"
    except (AttributeError, TypeError, KeyError, ValueError):
        pass
    return "changed"


def revision(router, policy):
    names = sorted(profile.name for profile in router.provider_registry.list())
    try:
        context = [_settings(router.cfg, names, True), _local(router),
                   [_cloud(router, provider) for provider in names]]
    except (AttributeError, TypeError, KeyError, ValueError):
        context = None
    return digest([policy, router.cfg.get(FIELD), context])


def verify_write(before, current, policy):
    if (before.get(FIELD) != current.get(FIELD)
            or before.get("provider_recovery") != current.get("provider_recovery")):
        raise ValueError(REVIEW)
    if policy["enabled"]:
        providers, local = _choices(policy)
        if _settings(before, providers, local) != _settings(current, providers, local):
            raise ValueError(REVIEW)


def allowed(router, scope):
    return scope.authority == router.cfg.get(FIELD) and status(router, scope.policy) == "automatic"


@contextmanager
def dispatch(router, scope):
    if not allowed(router, scope):
        raise ValueError(REVIEW)
    token = _CURRENT.set((router, scope))
    try:
        yield
    finally:
        _CURRENT.reset(token)


def recheck(router):
    current = _CURRENT.get()
    if current is not None and current[0] is router and not allowed(router, current[1]):
        raise ValueError(REVIEW)

from __future__ import annotations

import ipaddress

import httpx

from service_credentials import ServiceCredential, configured as credential_configured, credential_key, resolve

_TRUSTED = {
    "xai": "https://api.x.ai/v1",
    "openai": "https://api.openai.com/v1",
    "groq": "https://api.groq.com/openai/v1",
    "mistral": "https://api.mistral.ai/v1",
    "elevenlabs": "https://api.elevenlabs.io",
    "deepinfra": "https://api.deepinfra.com/v1/openai",
    "gemini": "https://generativelanguage.googleapis.com/v1beta",
    "minimax": "https://api.minimax.io/v1/t2a_v2",
}
_REVIEW = "Review the speech provider address and its saved key before trying again."


class SpeechProviderError(RuntimeError):
    pass


def _address(raw):
    if not isinstance(raw, str) or not raw or any(c.isspace() or not c.isprintable() for c in raw):
        raise SpeechProviderError(_REVIEW)
    base = raw.rstrip("/")
    try:
        url = httpx.URL(base)
        if (str(url) != base or not url.host or url.userinfo or b"@" in url.netloc
                or any(c in base for c in ("?", "#", "\\"))
                or any(code in base.lower() for code in ("%2f", "%5c", "%2e", "%25"))):
            raise SpeechProviderError(_REVIEW)
        if url.scheme != "https" and not (url.scheme == "http" and ipaddress.ip_address(url.host).is_loopback):
            raise SpeechProviderError(_REVIEW)
    except (ValueError, httpx.InvalidURL):
        raise SpeechProviderError(_REVIEW) from None
    return base


def _bound(provider, raw, *, shared):
    default = _TRUSTED[provider]
    if raw in (None, ""):
        return default
    base = _address(raw)
    if shared and provider == "minimax" and base == "https://api.minimax.io/anthropic":
        return default
    if shared and provider == "xai" and base == default.removesuffix("/v1"):
        return default
    return base


def _stored(router, name, target, provider):
    store = getattr(router, "credential_pools", None)
    if not name or store is None or not hasattr(store, "records"):
        return False
    cfg = getattr(store, "cfg", None)
    cloud = cfg.get("cloud", {}) if isinstance(cfg, dict) else {}
    if cloud:
        raw = cloud.get("credential_pools", {}).get(name, [])
        if not isinstance(raw, list) or any(
            not isinstance(row, dict) or not isinstance(row.get("secret"), str) or not row["secret"].strip()
            for row in raw
        ):
            raise SpeechProviderError(_REVIEW)
    rows = store.records(name)
    if not rows:
        return False
    shared = name == provider
    enabled = False
    for row in rows:
        if row.get("enabled") is False:
            continue
        base = row.get("base_url")
        if row.get("enabled", True) is not True or _bound(provider, base, shared=shared) != target:
            raise SpeechProviderError(_REVIEW)
        if shared and base in (None, ""):
            configured_base = cloud.get("provider_options", {}).get(name, {}).get("base_url")
            if _bound(provider, configured_base, shared=True) != target:
                raise SpeechProviderError(_REVIEW)
        if not isinstance(row["secret"], str) or not row["secret"].strip():
            raise SpeechProviderError(_REVIEW)
        enabled = True
    if not enabled:
        raise SpeechProviderError(_REVIEW)
    return True


def _selection(router, capability, definition, options):
    provider = definition["id"]
    default = _TRUSTED[provider]
    requested = None if provider in {"elevenlabs", "xai"} else (options or {}).get("base_url")
    target = _address(default if requested in (None, "") else requested)
    if _stored(router, credential_key(capability, provider), target, provider):
        return target, "service", "", ()
    shared = str(definition.get("shared_provider") or "")
    if _stored(router, shared, target, provider):
        return target, "inference", shared, ()
    if target != default:
        raise SpeechProviderError(_REVIEW)
    return target, "", shared, tuple(definition.get("env_vars") or ())


async def xai_candidates(router, capability):
    target = _TRUSTED["xai"]
    name = credential_key(capability, "xai")
    if _stored(router, name, target, "xai"):
        leases = router.credential_pools.leases(name)
    else:
        await router.ensure_oauth_fresh("xai")
        if _stored(router, name, target, "xai"):
            raise SpeechProviderError(_REVIEW)
        _stored(router, "xai", target, "xai")
        leases = router._credential_leases("xai")
        for lease in leases:
            base = _address(router.provider_base_url("xai", lease))
            if base not in (target, target.removesuffix("/v1")):
                raise SpeechProviderError(_REVIEW)
    return [(lease, target) for lease in leases]


def configured(router, capability, definition, options):
    if definition.get("auth") == "none":
        return True
    provider = definition["id"]
    try:
        if provider in _TRUSTED:
            _, _, shared, env_vars = _selection(router, capability, definition, options)
        else:
            shared = str(definition.get("shared_provider") or "")
            env_vars = tuple(definition.get("env_vars") or ())
        return credential_configured(router, capability, provider, env_vars=env_vars, shared_provider=shared)
    except Exception:
        return False


async def select(router, capability, definition, options=None):
    provider = definition["id"]
    try:
        selection = _selection(router, capability, definition, options)
        target, source, shared, env_vars = selection
        credential = await resolve(
            router, capability, provider, default_base_url=_TRUSTED[provider],
            env_vars=env_vars, shared_provider=shared,
        )
        if not credential.secret:
            raise SpeechProviderError(f"{definition['name']} needs an API key")
        if (source and credential.source != source
                or _bound(provider, credential.base_url, shared=credential.source == "inference") != target
                or selection != _selection(router, capability, definition, options)):
            raise SpeechProviderError(_REVIEW)
        return ServiceCredential(credential.secret, target, credential.source)
    except SpeechProviderError:
        raise
    except Exception:
        raise SpeechProviderError(_REVIEW) from None

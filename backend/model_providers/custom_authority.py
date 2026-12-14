from __future__ import annotations

import os
from hashlib import sha256
from ipaddress import ip_address
from urllib.parse import urlsplit

from .custom_endpoints import MAX_CUSTOM_ENDPOINTS, endpoint_id, endpoint_records, endpoint_url, normalize_endpoint


CHANGED = "The custom endpoint changed. Review its address and replace or remove the saved key."
NEW_ID = "Create a new custom endpoint to use another address."
RETIRED = "retired_custom_endpoint_ids"


def fingerprint(provider):
    return sha256(provider.strip().lower().encode()).hexdigest()


def retired(cloud, provider):
    entries = cloud.get(RETIRED, {})
    return not isinstance(entries, dict) or fingerprint(provider) in entries


def key_target(value):
    base = endpoint_url(value)
    url = urlsplit(base)
    if url.scheme != "https":
        try:
            if ip_address(url.hostname).is_loopback:
                return base
        except ValueError:
            pass
        raise ValueError("Use HTTPS or a loopback address for a custom endpoint key.")
    return base


def target(config, provider):
    cloud = config.get("cloud") or {}
    entries = cloud.get("custom_endpoints")
    if not provider.startswith("custom-") or not isinstance(entries, list) or retired(cloud, provider):
        raise ValueError(CHANGED)
    rows = [(i, row) for i, row in enumerate(entries)
            if isinstance(row, dict) and endpoint_id(row.get("id"), row.get("name")) == provider]
    if len(rows) != 1 or rows[0][0] >= MAX_CUSTOM_ENDPOINTS or rows[0][1].get("id") != provider:
        raise ValueError(CHANGED)
    row = rows[0][1]
    options = (cloud.get("provider_options") or {}).get(provider, {})
    for candidate in (row, options):
        if (not isinstance(candidate, dict) or candidate.get("enabled", True) is not True
                or candidate.get("synthetic_auth", False) is not False or candidate.get("profile", {}) != {}):
            raise ValueError(CHANGED)
    if row.get("api_style", "openai") not in ("openai", "") or row.get("wire_transport", "") != "":
        raise ValueError(CHANGED)
    base = endpoint_url(row.get("base_url"))
    if options.get("base_url", base) != base or (cloud.get("oauth") or {}).get(provider):
        raise ValueError(CHANGED)
    return base


def key_address(config, provider, requested=""):
    base = key_target(target(config, provider))
    if requested and requested != base:
        raise ValueError(CHANGED)
    return base


def pool_target(config, provider):
    base = target(config, provider)
    cloud = config["cloud"]
    entries = (cloud.get("credential_pools") or {}).get(provider, [])
    if not isinstance(entries, list) or (cloud.get("keys") or {}).get(provider):
        raise ValueError(CHANGED)
    if entries:
        key_target(base)
    prefix = "dpapi:" if os.name == "nt" else "fernet:"
    seen = set()
    for row in entries:
        if (not isinstance(row, dict) or not isinstance(row.get("enabled", True), bool)
                or not isinstance(row.get("id"), str) or not row["id"] or row["id"] in seen
                or not isinstance(row.get("secret"), str) or not row["secret"]):
            raise ValueError(CHANGED)
        seen.add(row["id"])
        if row.get("enabled", True) and (not row["secret"].startswith(prefix) or len(row["secret"]) == len(prefix)
                or row.get("base_url") != base):
            raise ValueError(CHANGED)
    return base


def profile_target(router, provider):
    base = pool_target(router.cfg, provider)
    profile = router.provider_profile(provider)
    if (router.provider_registry.origin(provider).get("kind") != "custom_endpoint"
            or profile is None or profile.name != provider or profile.base_url != base
            or profile.models_url != f"{base}/models" or profile.api_style != "openai"
            or profile.auth_style != "optional" or profile.env_vars):
        raise ValueError(CHANGED)
    return base


def usable(router, provider):
    try:
        profile_target(router, provider)
        rows = router.credential_pools.records(provider)
        return not rows or any(row.get("enabled", True) for row in rows)
    except (AttributeError, TypeError, ValueError):
        return False


def lease_target(router, provider, lease):
    base = profile_target(router, provider)
    if lease.provider != provider or lease.base_url != base:
        raise ValueError(CHANGED)
    entries = router.credential_pools.records(provider)
    if not lease.secret:
        if entries or lease.source != "anonymous":
            raise ValueError(CHANGED)
    elif not any(row["id"] == lease.credential_id and row.get("enabled", True) for row in entries):
        raise ValueError(CHANGED)
    return base


def planned_rows(config, raw):
    row = normalize_endpoint(raw)
    rows = endpoint_records(config)
    cloud = config.get("cloud", {})
    original = cloud.get("custom_endpoints", [])
    if not isinstance(original, list) or len(rows) != len(original):
        raise ValueError(CHANGED)
    by_id = {item["id"]: saved for item, saved in zip(rows, original)}
    provider = row["id"]

    def reserved(name):
        return (retired(cloud, name)
                or any(name in (cloud.get(key) or {}) for key in (
                    "keys", "credential_pools", "provider_options", "oauth", "credential_revisions",
                    "pool_strategies", "pool_cursors")))

    if not str(raw.get("id") or "").strip():
        if not isinstance(cloud.get(RETIRED, {}), dict):
            raise ValueError(CHANGED)
        index = 1
        while provider in by_id or reserved(provider):
            index += 1
            suffix = f"-{index}"
            provider = row["id"][:79 - len(suffix)].rstrip("-") + suffix
        row["id"] = provider
    if provider in by_id:
        if target(config, provider) != row["base_url"]:
            raise ValueError(NEW_ID)
    elif reserved(provider):
        raise ValueError(NEW_ID)
    elif len(rows) >= MAX_CUSTOM_ENDPOINTS:
        raise ValueError("custom endpoint limit reached")
    by_id[provider] = {**by_id.get(provider, {}), **row}
    return row, list(by_id.values())


def validation_key(router, raw, row):
    key = raw.get("api_key") or ""
    if not isinstance(key, str):
        raise ValueError("Invalid custom endpoint key.")
    if key.strip():
        key_target(row["base_url"])
        return key.strip()
    if not raw.get("id"):
        return ""
    provider = row["id"]
    if raw["id"] != provider or profile_target(router, provider) != row["base_url"]:
        raise ValueError(CHANGED)
    leases = router._credential_leases(provider)
    if not leases or router.provider_base_url(provider, leases[0]) != row["base_url"]:
        raise ValueError(CHANGED)
    return leases[0].secret

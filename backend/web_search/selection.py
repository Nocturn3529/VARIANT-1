"""Reopen a reviewed native search choice without an implicit account or endpoint."""

from __future__ import annotations

from typing import Any

import httpx

from service_credentials import resolve


_DEDICATED = {
    "brave-free": "https://api.search.brave.com",
    "exa": "https://api.exa.ai",
    "firecrawl": "https://api.firecrawl.dev",
    "keenable": "https://api.keenable.ai/v1",
    "parallel": "https://api.parallel.ai",
    "tavily": "https://api.tavily.com",
    "xai": "https://api.x.ai/v1",
}
_PUBLIC = {"exa": "https://mcp.exa.ai", "parallel": "https://search.parallel.ai"}
_CHANGED = "Review the web search provider and its credential in Settings."


def _origin(url: str) -> str:
    try:
        parsed = httpx.URL(url)
    except (httpx.InvalidURL, TypeError, ValueError):
        raise RuntimeError(_CHANGED) from None
    if (parsed.scheme not in {"http", "https"} or not parsed.host or parsed.userinfo
            or parsed.query or parsed.fragment):
        raise RuntimeError(_CHANGED)
    return str(parsed.copy_with(path="/")).rstrip("/")


def reviewed_access(cfg: dict, provider: str) -> str:
    if "native_choice" not in cfg:
        return ""
    row = cfg["native_choice"]
    if not isinstance(row, dict) or row.get("provider") != provider:
        raise RuntimeError(_CHANGED)
    access = row.get("access")
    if access not in ("anonymous", "saved"):
        raise RuntimeError(_CHANGED)
    base = _DEDICATED.get(provider, "")
    if provider in ("searxng", "tavily", "firecrawl"):
        block = cfg.get(provider)
        base = block.get("base_url") if isinstance(block, dict) else None
        if not isinstance(base, str) or not base:
            raise RuntimeError(_CHANGED)
    if access == "saved":
        if provider not in _DEDICATED or base.rstrip("/") != _DEDICATED[provider]:
            raise RuntimeError(_CHANGED)
    elif provider in ("brave-free", "xai"):
        raise RuntimeError(_CHANGED)
    else:
        base = _PUBLIC.get(provider, base)
    if row.get("origins") != [_origin(base)]:
        raise RuntimeError(_CHANGED)
    return access


async def reviewed_key(router: Any, provider: str, access: str) -> str:
    if access == "anonymous":
        return ""
    target = _DEDICATED[provider]
    credential = await resolve(router, "web", provider, default_base_url=target)
    if (credential.source != "service" or not credential.secret
            or credential.base_url.rstrip("/") != target):
        raise RuntimeError(_CHANGED)
    return credential.secret


def may_start(cfg: dict) -> bool:
    if "native_choice" not in cfg:
        return True
    reviewed_access(cfg, "searxng")
    row = cfg["native_choice"]
    return row.get("managed") is True and row.get("autostart") is True

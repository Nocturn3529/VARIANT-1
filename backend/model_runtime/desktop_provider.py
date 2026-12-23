from __future__ import annotations

import re

from model_runtime.context import LocalModelMismatch
from model_runtime.hermes_proxy import HERMES_PROXY_OPENAI_BASE
from model_runtime.ollama_cloud import OLLAMA_CLOUD_OPENAI_BASE, is_cloud_model_id
from model_runtime.verified_http import VerifiedLoopback

BASES = {
    "hermes": HERMES_PROXY_OPENAI_BASE,
    "ollama": OLLAMA_CLOUD_OPENAI_BASE,
    "lmstudio": "http://127.0.0.1:1234/v1",
}
_VERSION = re.compile(
    r"v?[0-9]+(?:\.[0-9]+){1,3}(?:-[A-Za-z0-9]+(?:[.-][A-Za-z0-9]+)*)?(?:\+[A-Za-z0-9]+(?:[.-][A-Za-z0-9]+)*)?"
)


class HelperUnavailable(LocalModelMismatch):
    def __init__(self):
        super().__init__("Cannot verify the desktop provider and selected model. Check the connection in Accounts.")


class DesktopProvider(VerifiedLoopback):
    def __init__(self, provider, model):
        super().__init__(BASES[provider].removesuffix("/v1"), HelperUnavailable)
        self.provider = provider
        self.model = model

    async def verify(self, connection, request):
        if request.url.raw_path != b"/v1/chat/completions" or any(
            header in request.headers for header in ("authorization", "cookie", "proxy-authorization", "x-api-key")
        ):
            raise HelperUnavailable()
        if self.provider == "hermes":
            health = await self.read_json(connection, "/health", 65536)
            if (health.get("status") != "ok" or health.get("authenticated") is not True
                    or health.get("upstream") != "Nous Portal" or health.get("error")):
                raise HelperUnavailable()
        if self.provider == "ollama":
            version = await self.read_json(connection, "/api/version", 4096)
            if (not is_cloud_model_id(self.model) or version.get("error")
                    or len(version["version"]) > 96 or not _VERSION.fullmatch(version["version"])):
                raise HelperUnavailable()
            listing = await self.read_json(connection, "/api/tags", 2 * 1024 * 1024)
            rows = _rows(listing, "models")
            available = {row.get("name") or row["model"] for row in rows
                         if not row.get("name") or row.get("model", row["name"]) == row["name"]}
            if self.model.casefold() not in {name.casefold() for name in available}:
                raise HelperUnavailable()
            return
        listing = await self.read_json(connection, "/v1/models", 4 * 1024 * 1024)
        available = {row["id"] for row in _rows(listing, "data")}
        if self.model not in available:
            raise HelperUnavailable()


def _rows(listing, field):
    rows = listing.get(field)
    if (listing.get("error") or listing.get("has_more", False) is not False
            or not isinstance(rows, list) or not 0 < len(rows) <= 4096):
        raise HelperUnavailable()
    return rows


def check_wire(provider, profile):
    if provider in BASES and (
        profile.name != provider or profile.api_style != "openai"
        or getattr(profile, "wire_transport", "") == "responses"
    ):
        raise HelperUnavailable()


def desktop_options(router, provider, model, key, url, sent_model):
    if provider not in BASES:
        return {}
    if url != BASES[provider] + "/chat/completions" or not model or model != sent_model:
        raise HelperUnavailable()
    if provider == "lmstudio":
        from model_runtime import lmstudio
        if key:
            return {"transport": lmstudio.Prompt(router, model, key)}
        if lmstudio.saved(router):
            raise HelperUnavailable()
    elif key:
        raise HelperUnavailable()
    return {"transport": DesktopProvider(provider, model)}

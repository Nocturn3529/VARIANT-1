"""Cloud browsers supply CDP connections to the same managed Fabric adapter.

Only session allocation/release uses a vendor API. Pages, observations and
actions retain the canonical Playwright/broker path and durable ownership.
"""
from __future__ import annotations

import json
from pathlib import Path
from tempfile import NamedTemporaryFile

import httpx

from . import lease_guard, lease_reply
from .models import BrowserUnavailable


PROVIDERS = {
    "browserbase": {"base": "https://api.browserbase.com", "path": "/v1/sessions", "header": "X-BB-API-Key", "url": "connectUrl", "release": "POST"},
    "browser-use": {"base": "https://api.browser-use.com", "path": "/api/v3/browsers", "header": "X-Browser-Use-API-Key", "url": "cdpUrl", "release": "PATCH"},
    "firecrawl": {"base": "https://api.firecrawl.dev", "path": "/v2/interact", "header": "Authorization", "url": "cdpUrl", "release": "DELETE"},
}


class CloudAPIError(BrowserUnavailable):
    def __init__(self, provider, status):
        self.status = status
        super().__init__(f"{provider} browser API returned HTTP {status}.")


class CloudBrowserLease:
    def __init__(self, options: dict, profile_dir: str, credential_resolver, *, client_factory=None):
        self.provider = options["cloud_provider"]
        self.definition = PROVIDERS[self.provider]
        self.path = Path(profile_dir) / "cloud-lease.json"
        self._project = options.get("project_id") if self.provider == "browserbase" else None
        self.resolve = credential_resolver
        self.client_factory = client_factory or httpx.AsyncClient
        self.lease = lease_guard.receipt(self.path)
        self._headers = {}
        self._base = self.definition["base"]

    def _check(self):
        if self.lease != lease_guard.receipt(self.path):
            raise BrowserUnavailable("The saved cloud browser session changed. Review it before reconnecting.")

    def _save(self, value):
        value = {"provider": self.provider, **value}
        if value.get("state") == "closed":
            value.pop("proof", None)
        self.path.parent.mkdir(parents=True, exist_ok=True)
        with NamedTemporaryFile(dir=self.path.parent, mode="w", encoding="utf-8", delete_on_close=False) as staged:
            json.dump(value, staged)
            staged.close()
            self._check()
            Path(staged.name).replace(self.path)
        self.lease = value

    async def _authenticate(self):
        self._check()
        if self.resolve is None:
            raise BrowserUnavailable("Cloud browser credentials are unavailable.")
        credential = await self.resolve(self.provider, self.definition["base"])
        if not credential.secret:
            raise BrowserUnavailable(f"Connect the {self.provider} browser credential in Tools & Keys.")
        self._check()
        self._mac = lease_guard.verify(self.lease, self.provider, self.path.parent, self._project,
                                       self.definition["base"], credential)
        self._headers = {self.definition["header"]: ("Bearer " if self.provider == "firecrawl" else "") + credential.secret}

    def _record(self, state, identifier):
        proof = lease_guard.proof(self._mac, state, identifier)
        self._save({"state": state, "id": identifier, "proof": proof})

    async def _request(self, method, path, **kwargs):
        self._check()
        body = bytearray()
        async with self.client_factory(timeout=30, trust_env=False, follow_redirects=False) as client:
            async with client.stream(method, self._base + path, headers=self._headers, **kwargs) as response:
                self._check()
                status = response.status_code
                if not 200 <= status < 300:
                    raise CloudAPIError(self.provider, status)
                async for chunk in response.aiter_bytes():
                    if len(body) + len(chunk) > 1048576:
                        raise BrowserUnavailable("The cloud browser response was too large to verify.")
                    body.extend(chunk)
        self._check()
        return status, lease_reply.decode(body) if body else None

    async def _probe(self):
        identifier = self.lease["id"]
        proved = "proof" in self.lease
        path = self.definition["path"]
        if self.provider != "firecrawl":
            path += "/" + identifier
        try:
            _, row = await self._request("GET", path)
        except CloudAPIError as exc:
            if proved and self.provider != "firecrawl" and exc.status == 404:
                return None
            raise
        return lease_reply.find_session(row, self.provider, identifier, self._project, proved)

    async def _confirm_release(self):
        if await self._probe() is not None:
            raise BrowserUnavailable("Browser release is unconfirmed. Check the session with the provider.")
        self._save({**self.lease, "state": "closed"})

    async def connect(self) -> str:
        with lease_guard.using(self.path, self.provider):
            return await self._connect()

    async def _connect(self) -> str:
        if self.lease.get("state") in {"creating", "unknown"} and "id" not in self.lease:
            raise BrowserUnavailable("Cloud browser creation was interrupted without a session receipt. Check the provider's sessions before retrying this connection.")
        await self._authenticate()
        if self.lease.get("state") == "unknown":
            await self._confirm_release()
        if self.lease.get("state") == "active":
            session = await self._probe()
            if session is not None:
                if "proof" not in self.lease:
                    self._record("active", self.lease["id"])
                return lease_reply.endpoint(session, self.definition)
            self._save({**self.lease, "state": "closed"})
        payload = {}
        if self.provider == "browserbase":
            payload = {"projectId": self._project, "keepAlive": False}
        elif self.provider == "firecrawl":
            payload = {"ttl": 3600}
        self._save({"state": "creating"})
        try:
            _, session = await self._request("POST", self.definition["path"], json=payload)
            lease_reply.validate(session, self._project)
            identifier = session.get("id")
            key = self._headers[self.definition["header"]].removeprefix("Bearer ")
            lease_guard.check_identifier(identifier, key)
        except CloudAPIError as exc:
            rejected = exc.status in {400, 401, 403, 404, 422}
            self._save({"state": "closed" if rejected else "unknown"})
            raise
        except BaseException:
            self._save({"state": "unknown"})
            raise
        self._record("active", identifier)
        if not lease_reply.running(session):
            raise BrowserUnavailable("The cloud browser session already ended.")
        return lease_reply.endpoint(session, self.definition)

    async def close(self):
        if not self.lease.get("id") or self.lease.get("state") == "closed":
            return
        with lease_guard.using(self.path, self.provider):
            await self._close()

    async def _close(self):
        if not self._headers:
            await self._authenticate()
        if self.lease["state"] == "unknown":
            return await self._confirm_release()
        if "proof" not in self.lease and await self._probe() is None:
            self._save({**self.lease, "state": "closed"})
            return
        identifier = self.lease["id"]
        payload = ({"projectId": self._project, "status": "REQUEST_RELEASE"}
                   if self.provider == "browserbase" else {"action": "stop"})
        kwargs = {} if self.provider == "firecrawl" else {"json": payload}
        self._record("unknown", identifier)
        try:
            status, row = await self._request(self.definition["release"],
                                              self.definition["path"] + "/" + identifier, **kwargs)
        except CloudAPIError as exc:
            if exc.status != 404:
                raise
        else:
            if status != 204 and (status == 202 or row is None
                                  or not lease_reply.released(row, self.provider, identifier, self._project)):
                return await self._confirm_release()
        self._save({**self.lease, "state": "closed"})

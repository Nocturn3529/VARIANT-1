from __future__ import annotations

import asyncio
import hashlib
import hmac

import httpcore
import httpx

from model_runtime.context import catalog_context_windows
from model_runtime.desktop_provider import BASES, HelperUnavailable, _rows
from model_runtime.verified_http import VerifiedLoopback

PROVIDER = "lmstudio"


def _check(condition):
    if not condition:
        raise HelperUnavailable()


def _base(router):
    profile = router.provider_profile(PROVIDER)
    base = BASES[PROVIDER]
    _check(router.provider_registry.origin(PROVIDER).get("kind") == "builtin"
           and profile.api_style == "openai" and profile.auth_style == "optional"
           and profile.base_url == base and not profile.models_url
           and router.provider_base_url(PROVIDER) == base)
    return base


def saved(router):
    return bool(router.credential_pools.records(PROVIDER))


def _lease(router, revision):
    _check(type(revision) is int and revision >= 0 and router.credential_pools.revision(PROVIDER) == revision)
    rows = router.credential_pools.records(PROVIDER)
    _check(len(rows) == 1 and rows[0].get("enabled", True) is True)
    leases = router._credential_leases(PROVIDER)
    _check(len(leases) == 1 and leases[0].secret and leases[0].credential_id == rows[0].get("id"))
    lease = leases[0]
    base = _base(router)
    _check(router.provider_base_url(PROVIDER, lease) == base and (lease.base_url or base) == base)
    return lease


def _digest(value):
    return hashlib.sha256(value.encode("ascii")).digest()


def approved_revision(review):
    keys = {"type", "provider", "request_id", "expected_revision", "check_desktop", "use_saved_key"}
    _check(isinstance(review, dict) and review.keys() == keys
           and review["type"] == "cloud:provider:check" and review["provider"] == PROVIDER
           and isinstance(review["request_id"], str) and review["request_id"].strip()
           and len(review["request_id"]) <= 128
           and review["use_saved_key"] is True and review["check_desktop"] is True)
    return review["expected_revision"]


def _current(router):
    return getattr(router, "_lmstudio_session", None)


def forget(router):
    session = _current(router)
    if session is not None:
        router._lmstudio_session = None
        getattr(router, "_provider_account_checks", {}).pop(PROVIDER, None)
        router._model_context_windows.pop(PROVIDER, None)
    return session


def revoke(router):
    session = forget(router)
    if session is not None:
        import background_tasks
        background_tasks.spawn(session.aclose(), name="lmstudio-close")


async def shutdown(router):
    session = forget(router)
    if session is not None:
        await session.aclose()


class Session(VerifiedLoopback):
    retain = True

    def __init__(self, router, revision):
        lease = _lease(router, revision)
        super().__init__(_base(router), HelperUnavailable)
        self.router = router
        self.revision = revision
        self.credential_id = lease.credential_id
        self.fingerprint = _digest(lease.secret)
        self.models = ()
        self.lock = asyncio.Lock()
        self.selected = None

    def key(self):
        _check(_current(self.router) is self)
        lease = _lease(self.router, self.revision)
        _check(lease.credential_id == self.credential_id
               and hmac.compare_digest(_digest(lease.secret), self.fingerprint))
        return lease.secret

    def connected(self):
        return (self._connection is not None and self._connection.is_available()
                and not self._connection.has_expired())

    async def listing(self, connection):
        auth = {"Authorization": "Bearer " + self.key()}
        listing = await self.read_json(connection, "/models", 4 * 1024 * 1024, auth)
        self.key()
        _check(self.connected())
        rows = _rows(listing, "data")
        ids = [row["id"] for row in rows]
        _check(all(isinstance(name, str) and name.strip() == name and 0 < len(name) <= 256 for name in ids)
               and len(set(ids)) == len(ids))
        return rows, tuple(sorted(ids))

    async def open(self):
        connection = await self._socket(httpcore.URL(self.base))
        rows, self.models = await self.listing(connection)
        self.router._model_context_windows[PROVIDER] = catalog_context_windows(rows)
        return self.models

    async def verify(self, connection, request):
        _check(request.url.raw_path == b"/v1/chat/completions"
               and request.headers.get("authorization") == "Bearer " + self.key()
               and not any(name in request.headers for name in ("cookie", "proxy-authorization", "x-api-key")))
        _, models = await self.listing(connection)
        _check(models == self.models and self.selected in models)


async def authorize(router, revision):
    session = Session(router, revision)
    router._lmstudio_session = session
    try:
        async with asyncio.timeout(10):
            return await session.open()
    except BaseException:
        if _current(router) is session:
            forget(router)
        await session.aclose()
        raise


def ready(router):
    session = _current(router)
    return bool(session and session.models and (session.lock.locked() or session.connected()))


async def list_models(router):
    base = _base(router)
    session = _current(router)
    if session is None and not saved(router):
        transport = VerifiedLoopback(base, HelperUnavailable)
        try:
            async with asyncio.timeout(10):
                connection = await transport._socket(httpcore.URL(base))
                listing = await transport.read_json(connection, "/models", 4 * 1024 * 1024)
            _check(not saved(router) and _current(router) is None and _base(router) == base)
            rows = _rows(listing, "data")
            router._model_context_windows[PROVIDER] = catalog_context_windows(rows)
            return sorted({row["id"] for row in rows if isinstance(row["id"], str) and row["id"]})
        except Exception:
            raise HelperUnavailable() from None
        finally:
            await transport.aclose()
    _check(session is not None)
    try:
        session.key()
        _check(session.models and (session.lock.locked() or session.connected()))
    except Exception:
        if session.models:
            revoke(router)
        raise HelperUnavailable() from None
    return list(session.models)


class Prompt(httpx.AsyncBaseTransport):
    def __init__(self, router, model, key):
        session = _current(router)
        _check(session is not None and session.models)
        try:
            _check(model in session.models and (session.lock.locked() or session.connected())
                   and hmac.compare_digest(_digest(session.key()), _digest(key)))
        except Exception:
            revoke(router)
            raise HelperUnavailable() from None
        self.session = session
        self.model = model
        self.active = False
        self.accepted = False

    async def handle_async_request(self, request):
        session = self.session
        _check(not self.active)
        try:
            async with asyncio.timeout(request.extensions.get("timeout", {}).get("pool") or 30):
                await session.lock.acquire()
        except TimeoutError:
            raise HelperUnavailable() from None
        self.active = True
        _check(session.connected() and _current(session.router) is session)
        session.selected = self.model
        response = await session.handle_async_request(request)
        if response.status_code != 200:
            await response.aclose()
            raise HelperUnavailable()
        self.accepted = True
        return response

    async def __aexit__(self, exc_type, exc_value, traceback):
        if exc_type is not None:
            self.accepted = False
        await self.aclose()

    async def aclose(self):
        if self.active:
            self.active = False
            session = self.session
            session.selected = None
            try:
                if not self.accepted or not session.connected():
                    if _current(session.router) is session:
                        forget(session.router)
                    await session.aclose()
            finally:
                session.lock.release()

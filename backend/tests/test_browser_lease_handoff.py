"""Reopening a profile must retain its existing cloud session and release credential."""

import asyncio
import base64
import hashlib
import hmac
import json
from types import SimpleNamespace
from unittest.mock import AsyncMock

import httpx
import pytest

import service_credentials
import service_settings
from browser_fabric.cloud import CloudBrowserLease, PROVIDERS
from browser_fabric.models import BrowserUnavailable
from tests.test_service_settings import host

SECRET = "test-key-not-a-credential"
ID = "lease-1"
PROVIDER = "browserbase"
PROJECT = "fixture-project"


def persist(directory, *, state="active", signed=False):
    directory.mkdir(parents=True, exist_ok=True)
    receipt = {"provider": PROVIDER, "state": state}
    if state == "active":
        receipt["id"] = ID
    if signed:
        payload = "\0".join(("variant1.browser.lease.v1", PROVIDERS[PROVIDER]["base"], directory.name,
                            PROJECT, "active", ID)).encode()
        tag = hmac.new(SECRET.encode(), payload, hashlib.sha256).digest()
        receipt["proof"] = base64.urlsafe_b64encode(tag).rstrip(b"=").decode()
    path = directory / "cloud-lease.json"
    path.write_text(json.dumps(receipt))
    return path


def profile(root, native=False):
    if native:
        return root / "native" / ("a" * 64) / "profiles" / ("e" * 64)
    return root / ("profile_" + "b" * 32)


def enable(host, tmp_path):
    browser = SimpleNamespace(profile_root=str(tmp_path))
    host.require_runtime = lambda: SimpleNamespace(browser=browser)
    service_credentials.replace(host.router, "browser", PROVIDER, SECRET)
    return rows(host)["browser:" + PROVIDER]


def rows(host):
    return {r["id"]: r for r in service_settings.snapshot(host)["items"]}


@pytest.mark.parametrize("native", [False, True])
@pytest.mark.parametrize("state", ["active", "creating", "unknown"])
def test_python_editor_preserves_release_key(tmp_path, host, native, state):
    row = enable(host, tmp_path)
    assert row["editable"] and row["stored"]
    path = persist(profile(tmp_path, native), state=state, signed=state == "active")
    original = path.read_bytes()
    message = {"service": "browser", "provider": PROVIDER, "expected_revision": row["revision"]}
    for op in ("set", "clear"):
        with pytest.raises(service_settings.SettingsConflict):
            service_settings.mutate(host, op, {**message, "key": "replacement"})
    checked = rows(host)
    assert not checked["browser:browserbase"]["editable"]
    assert checked["browser:firecrawl"]["editable"] and checked["web:firecrawl"]["editable"]
    assert path.read_bytes() == original
    persist(profile(tmp_path, native), state="closed")
    assert not service_settings.mutate(host, "clear", message)["item"]["stored"]


@pytest.mark.parametrize("invalid", [b"invalid", b"[]", b" " * 4097,
                                     b'{"provider":"browserbase","state":"active","state":"closed"}'])
def test_unreadable_lease_restricts_only_browser_keys(tmp_path, host, invalid):
    enable(host, tmp_path)
    path = persist(profile(tmp_path))
    path.write_bytes(invalid)
    current = rows(host)
    assert current["models:huggingface"]["editable"]
    assert current["web:firecrawl"]["editable"]
    assert all(not row["editable"] for row in current.values() if row["service"] == "browser")
    assert path.read_bytes() == invalid


def client(requests):
    def handler(request):
        requests.append((request.method, request.url.path))
        if request.method == "POST" and request.url.path.endswith("/" + ID):
            return httpx.Response(204)
        return httpx.Response(200, json={"id": ID, "status": "active", "connectUrl": "wss://fixture.browserbase.com/cdp"})
    return lambda **kwargs: httpx.AsyncClient(transport=httpx.MockTransport(handler), **kwargs)


def browser(directory, requests, *, key=SECRET, project=PROJECT, endpoint=""):
    settings = {"cloud_provider": PROVIDER, "project_id": project, "mode": "cloud"}
    resolver = AsyncMock(return_value=SimpleNamespace(secret=key, base_url=endpoint))
    return CloudBrowserLease(settings, str(directory), resolver, client_factory=client(requests))


@pytest.mark.asyncio
@pytest.mark.parametrize("change", ["key", "project", "endpoint", "receipt", "directory"])
@pytest.mark.parametrize("operation", ["connect", "close"])
async def test_changed_signed_lease_is_refused_before_request(tmp_path, change, operation):
    directory = profile(tmp_path)
    path = persist(directory, signed=True)
    options = {}
    if change == "directory":
        directory = path.parent.rename(tmp_path / ("profile_" + "d" * 32))
        path = directory / path.name
    elif change == "receipt":
        row = json.loads(path.read_text())
        row["id"] = "other"
        path.write_text(json.dumps(row))
    else:
        options[change] = "https://replacement.invalid" if change == "endpoint" else "changed"
    before = path.read_bytes()
    requests = []
    lease = browser(directory, requests, **options)
    with pytest.raises(BrowserUnavailable):
        await getattr(lease, operation)()
    assert not requests and path.read_bytes() == before


@pytest.mark.asyncio
async def test_python_releases_an_original_signed_lease_without_reallocating_or_leaving_a_stale_proof(tmp_path):
    directory = profile(tmp_path)
    path = persist(directory, signed=True)
    requests = []
    lease = browser(directory, requests)
    assert await lease.connect() == "wss://fixture.browserbase.com/cdp"
    await lease.close()
    assert requests == [("GET", "/v1/sessions/" + ID), ("POST", "/v1/sessions/" + ID)]
    assert json.loads(path.read_text()) == {"id": ID, "provider": PROVIDER, "state": "closed"}


@pytest.mark.asyncio
@pytest.mark.parametrize("change", ["different_id", "disk"])
async def test_a_stale_reconnect_cannot_adopt_an_unrelated_browser(tmp_path, change):
    directory = profile(tmp_path)
    path = persist(directory, signed=True)
    calls = []

    def changed(request):
        calls.append(request.method)
        if change == "disk":
            persist(directory, state="unknown")
        return httpx.Response(200, json={"id": ID if change == "disk" else "different",
                                        "status": "active", "connectUrl": "wss://fixture.browserbase.com/cdp"})

    lease = browser(directory, [])
    lease.client_factory = lambda **kw: httpx.AsyncClient(transport=httpx.MockTransport(changed), **kw)
    with pytest.raises(BrowserUnavailable):
        await lease.connect()
    assert calls == ["GET"]
    assert json.loads(path.read_text())["state"] == ("unknown" if change == "disk" else "active")


@pytest.mark.asyncio
async def test_pending_resolution_holds_the_original_key_until_cancelled(tmp_path, host):
    row = enable(host, tmp_path)
    entered = asyncio.Event()

    async def wait_for_key(*args):
        entered.set()
        await asyncio.Event().wait()

    requests = []
    lease = browser(profile(tmp_path), requests)
    lease.resolve = wait_for_key
    task = asyncio.create_task(lease.connect())
    try:
        await asyncio.wait_for(entered.wait(), timeout=3)
        message = {"expected_revision": row["revision"], "service": "browser", "provider": PROVIDER}
        with pytest.raises(service_settings.SettingsConflict):
            service_settings.mutate(host, "clear", message)
    finally:
        task.cancel()
        with pytest.raises(asyncio.CancelledError):
            await task
    assert not requests and not service_settings.mutate(host, "clear", message)["item"]["stored"]

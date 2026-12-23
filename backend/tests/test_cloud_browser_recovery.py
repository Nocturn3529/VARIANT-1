import asyncio
import base64
import hashlib
import hmac
import json
from types import SimpleNamespace
from unittest.mock import AsyncMock

import httpx
import pytest

from browser_fabric.cloud import CloudBrowserLease, PROVIDERS
from browser_fabric.models import BrowserUnavailable

SECRET = "disposable-only"
SESSION = "exact-session"
PROJECT = "project-a"


def tag(directory, provider, state, identifier=SESSION):
    data = "\0".join(("variant1.browser.lease.v1", PROVIDERS[provider]["base"], directory.name,
                      PROJECT if provider == "browserbase" else "", state, identifier))
    return base64.urlsafe_b64encode(hmac.digest(SECRET.encode(), data.encode(), hashlib.sha256)).rstrip(b"=").decode()


def original(directory, provider, signed=False):
    path = directory / "cloud-lease.json"
    row = {"provider": provider, "state": "active", "id": SESSION}
    if signed:
        row["proof"] = tag(directory, provider, "active")
    path.write_text(json.dumps(row))
    return path


def mock_lease(directory, provider, responder, key=SECRET):
    resolve = AsyncMock(return_value=SimpleNamespace(secret=key, base_url=""))
    factory = lambda **kw: httpx.AsyncClient(transport=httpx.MockTransport(responder), **kw)
    return CloudBrowserLease({"cloud_provider": provider, "project_id": PROJECT}, str(directory), resolve,
                             client_factory=factory)


def session(provider):
    target = PROVIDERS[provider]["base"].replace("https://api.", "wss://cdp.") + "/session"
    return {"id": SESSION, "projectId": PROJECT, "status": "running", PROVIDERS[provider]["url"]: target}


@pytest.mark.asyncio
@pytest.mark.parametrize("action", ["connect", "close"])
@pytest.mark.parametrize("change", ["different-id", "wrong-project", "absent-project", "not-found",
                                    "failed", "bad-status", "duplicate-list", "missing-list-entry"])
async def test_unverified_original_cannot_be_adopted_or_closed(tmp_path, action, change):
    provider = "firecrawl" if "list" in change else "browserbase"
    path = original(tmp_path, provider)
    before = path.read_bytes()
    requests = []

    def respond(request):
        requests.append(request.method)
        row = session(provider)
        if change == "different-id":
            row["id"] = "other"
        elif change == "wrong-project":
            row["projectId"] = "project-b"
        elif change == "absent-project":
            del row["projectId"]
        elif change == "not-found":
            return httpx.Response(404)
        elif change == "failed":
            row["success"] = False
        elif change == "bad-status":
            row["status"] = "not-sure"
        else:
            row = {"sessions": [row, row] if change == "duplicate-list" else []}
        return httpx.Response(200, json=row)

    with pytest.raises(BrowserUnavailable):
        await getattr(mock_lease(tmp_path, provider, respond), action)()
    assert requests == ["GET"]
    assert path.read_bytes() == before


@pytest.mark.asyncio
@pytest.mark.parametrize("provider", sorted(PROVIDERS))
@pytest.mark.parametrize("existing", [False, True])
async def test_active_proof_survives_reopening_and_rejects_replaced_key(tmp_path, provider, existing):
    calls = []
    if existing:
        original(tmp_path, provider)

    def respond(request):
        calls.append(request.method)
        row = session(provider)
        if request.method == "GET" and provider == "firecrawl":
            row = {"sessions": [row]}
        return httpx.Response(200, json=row)

    instance = mock_lease(tmp_path, provider, respond)
    assert await instance.connect() == session(provider)[PROVIDERS[provider]["url"]]
    assert json.loads(instance.path.read_text())["proof"] == tag(tmp_path, provider, "active")
    assert SECRET not in instance.path.read_text()
    with pytest.raises(BrowserUnavailable):
        await mock_lease(tmp_path, provider, respond, "replacement").close()
    assert calls == ["GET" if existing else "POST"]


@pytest.mark.asyncio
@pytest.mark.parametrize("provider", sorted(PROVIDERS))
@pytest.mark.parametrize("reason", ["lost-response", "cancelled", "wrong-id", "still-running"])
async def test_interrupted_release_is_checked_without_submitting_it_twice(tmp_path, provider, reason):
    path = original(tmp_path, provider, signed=True)
    calls = []
    ended = False

    def respond(request):
        calls.append(request.method)
        row = session(provider)
        if request.method == "GET":
            if ended:
                row["status"] = "stopped"
            if provider == "firecrawl":
                row = {"sessions": [row]}
            return httpx.Response(200, json=row)
        if reason == "lost-response":
            raise httpx.ReadTimeout("lost")
        if reason == "cancelled":
            raise asyncio.CancelledError()
        if reason == "wrong-id":
            row.update(id="another", status="stopped")
        return httpx.Response(200, json=row)

    with pytest.raises((httpx.ReadTimeout, asyncio.CancelledError, BrowserUnavailable)):
        await mock_lease(tmp_path, provider, respond).close()
    pending = json.loads(path.read_text())
    assert pending == {"state": "unknown", "provider": provider, "id": SESSION,
                       "proof": tag(tmp_path, provider, "release")}
    with pytest.raises(BrowserUnavailable):
        await mock_lease(tmp_path, provider, respond).close()
    assert json.loads(path.read_text()) == pending
    ended = True
    await mock_lease(tmp_path, provider, respond).close()
    assert json.loads(path.read_text()) == {"provider": provider, "state": "closed", "id": SESSION}
    assert calls[0] == PROVIDERS[provider]["release"]
    assert calls[1:] == ["GET"] * (len(calls) - 1)
    assert len(calls) >= 3


@pytest.mark.asyncio
@pytest.mark.parametrize("endpoint", ["http://127.0.0.1", "ws://fixture.browserbase.com",
                                      "wss://fixture.browserbase.com.evil.invalid",
                                      "wss://notbrowserbase.com", "wss://fixture.browserbase.com:80",
                                      "wss://fixture.browserbase.com#token", "wss://key@browserbase.com",
                                      "wss://fixture.browserbase.com\\@invalid.example"])
async def test_cdp_must_stay_with_the_provider_without_losing_release_evidence(tmp_path, endpoint):
    calls = []

    def respond(request):
        calls.append(request.method)
        if request.url.path.endswith("/" + SESSION):
            return httpx.Response(204)
        return httpx.Response(200, json={**session("browserbase"), "connectUrl": endpoint})

    lease = mock_lease(tmp_path, "browserbase", respond)
    with pytest.raises(BrowserUnavailable):
        await lease.connect()
    assert json.loads(lease.path.read_text())["proof"] == tag(tmp_path, "browserbase", "active")
    assert endpoint not in lease.path.read_text()
    await lease.close()
    assert json.loads(lease.path.read_text())["state"] == "closed"
    assert calls == ["POST", "POST"]


@pytest.mark.asyncio
@pytest.mark.parametrize("problem", ["conflict", "timeout", "duplicate", "oversize", "bad-id", "echo", "wrong-project"])
async def test_ambiguous_create_cannot_be_retried_or_write_secrets(tmp_path, problem):
    calls = []

    def respond(request):
        calls.append(request.method)
        if problem in ("conflict", "timeout"):
            return httpx.Response(409 if problem == "conflict" else 408)
        if problem == "duplicate":
            return httpx.Response(200, content=b'{"id":"x","id":"y"}')
        row = session("browserbase")
        if problem == "oversize":
            row["field"] = "X" * 1048576
        elif problem == "bad-id":
            row["id"] = "../invalid"
        elif problem == "echo":
            row["id"] = "session-" + SECRET
        else:
            row["projectId"] = "replacement"
        return httpx.Response(200, json=row)

    for _ in range(2):
        instance = mock_lease(tmp_path, "browserbase", respond)
        with pytest.raises(BrowserUnavailable):
            await instance.connect()
        assert json.loads(instance.path.read_text()) == {"provider": "browserbase", "state": "unknown"}
    assert calls == ["POST"]

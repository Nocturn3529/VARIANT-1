import json

import httpx
import pytest

import service_credentials
from browser_fabric.cloud import CloudBrowserLease, PROVIDERS
from browser_fabric.models import BrowserUnavailable
from tests.test_service_settings import host

KEY = "disposable-browser-key"


def endpoint(provider):
    return PROVIDERS[provider]["base"].replace("https://api.", "wss://fixture.") + "/cdp"


def lease_for(directory, router, provider, requests):
    async def resolve(name, origin):
        return await service_credentials.resolve(router, "browser", name, default_base_url=origin)

    def handle(request):
        requests.append((str(request.url), request.headers.get(PROVIDERS[provider]["header"])))
        if request.method == PROVIDERS[provider]["release"] and request.url.path.endswith("/fixture"):
            return httpx.Response(204)
        session = {"id": "fixture", "status": "active", PROVIDERS[provider]["url"]: endpoint(provider)}
        return httpx.Response(200, json={**session, "sessions": [session]})

    def client(**kwargs):
        return httpx.AsyncClient(transport=httpx.MockTransport(handle), **kwargs)

    return CloudBrowserLease({"cloud_provider": provider, "project_id": "example"}, str(directory),
                             resolve, client_factory=client)


@pytest.mark.asyncio
@pytest.mark.parametrize("provider", sorted(PROVIDERS))
@pytest.mark.parametrize("action", ["allocate", "reopen", "release", "after-close"])
async def test_moved_browser_record_is_held_before_any_request_or_lease_write(tmp_path, host, provider, action):
    pool = host.router.credential_pools
    name = service_credentials.credential_key("browser", provider)
    pool.add(name, KEY, base_url="https://changed.invalid")
    path = tmp_path / "cloud-lease.json"
    if action != "allocate":
        state = "closed" if action == "after-close" else "active"
        path.write_text(json.dumps({"provider": provider, "state": state, "id": "fixture"}))
    before = path.read_bytes() if path.exists() else None
    requests = []
    lease = lease_for(tmp_path, host.router, provider, requests)
    try:
        await (lease.close() if action == "release" else lease.connect())
    except BrowserUnavailable as exc:
        assert KEY not in str(exc)
    else:
        pytest.fail(f"Unexpected {action} request to {[url for url, _ in requests]}")
    assert not requests
    assert (path.read_bytes() if path.exists() else None) == before


@pytest.mark.asyncio
@pytest.mark.parametrize("provider", sorted(PROVIDERS))
@pytest.mark.parametrize("destination", ["legacy", "fixed", "trailing-slash"])
async def test_browser_record_works_at_its_registered_origin(tmp_path, host, provider, destination):
    origin = PROVIDERS[provider]["base"]
    configured = {"legacy": "", "fixed": origin, "trailing-slash": origin + "/"}[destination]
    name = service_credentials.credential_key("browser", provider)
    host.router.credential_pools.add(name, KEY, base_url=configured)
    requests = []
    lease = lease_for(tmp_path, host.router, provider, requests)
    assert await lease.connect() == endpoint(provider)
    await lease_for(tmp_path, host.router, provider, requests).close()
    assert len(requests) == 2
    assert all(url.startswith(origin + "/") for url, _ in requests)
    assert all(value == ("Bearer " if provider == "firecrawl" else "") + KEY for _, value in requests)
    assert KEY not in lease.path.read_text()

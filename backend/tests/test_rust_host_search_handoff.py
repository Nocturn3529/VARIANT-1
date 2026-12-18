"""Use only the web search destination and key mode reviewed before a host change."""

import json
from types import SimpleNamespace
from unittest.mock import AsyncMock

import httpx
import pytest

from tests.test_rust_host import BINARY, frame, provider, running
from tests.test_rust_host_search_choices import item, read, select
from tests.test_rust_host_speech import options as selected
from tests.test_rust_host_web import KEY, command, disabled
from tools import ToolsConfig
from web_search import providers


pytestmark = [
    pytest.mark.skipif(not BINARY, reason="requires the Rust host"),
    pytest.mark.asyncio,
]


@pytest.fixture
def outbound(monkeypatch):
    calls = []
    redirect = []
    client = httpx.AsyncClient

    def handle(request):
        target = str(request.url.copy_with(path="/", query=None)).rstrip("/")
        secret = next((request.headers[name] for name in (
            "authorization", "x-api-key", "x-subscription-token"
        ) if name in request.headers), None)
        calls.append((target, bool(secret)))
        if redirect and len(calls) == 1:
            return httpx.Response(307, headers={"Location": "https://other.invalid/search"})
        return httpx.Response(200, json={
            "results": [], "data": {"web": []}, "web": {"results": []},
            "result": {"content": [{"type": "text", "text": '{"results":[]}'}]},
        })

    def isolate():
        for name in ("EXA_API_KEY", "PARALLEL_API_KEY", "FIRECRAWL_API_KEY",
                     "TAVILY_API_KEY", "KEENABLE_API_KEY", "BRAVE_API_KEY", "XAI_API_KEY"):
            monkeypatch.setenv(name, "fixture-only-unreviewed")
        for name in ("TAVILY_BASE_URL", "FIRECRAWL_API_URL", "SEARXNG_URL"):
            monkeypatch.setenv(name, "https://unreviewed.invalid")
        monkeypatch.setattr(httpx, "AsyncClient",
                            lambda **kw: client(**kw, transport=httpx.MockTransport(handle)))

    return SimpleNamespace(isolate=isolate, calls=calls, redirect=redirect)


def choose(tmp_path, name, *, save=False):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert frame(ws, "hello")["web_search_choices"]
            if save:
                command(ws, "credential:set", "save", provider=name, key=KEY)
            state = read(ws)
            reviewed = item(state, name)
            assert reviewed["access"] == ("saved" if save else "anonymous")
            select(ws, state, name)
        host.shutdown()
    return reviewed["origins"][0]


@pytest.mark.parametrize("name", ["exa", "parallel", "tavily", "firecrawl", "keenable"])
async def test_reviewed_anonymous_search_cannot_pick_up_an_inherited_key(
    tmp_path, provider, disabled, outbound, name,
):
    tools, _ = disabled
    target = choose(tmp_path, name)
    outbound.isolate()
    cfg = ToolsConfig(str(tools))
    await providers.search("only synthetic text", cfg=cfg.web_search)
    assert outbound.calls == [(target, False)]
    status = providers.public_status(cfg.web_search)
    [active] = [row for row in status["providers"] if row["active"]]
    assert not active["configured"] and active["available"]
    assert not provider.searches


async def test_searxng_search_preserves_the_effective_port(tmp_path, provider, disabled, outbound):
    tools, _ = disabled
    tools.write_text(json.dumps({"web_search": {"provider": "disabled", "searxng": {
        "base_url": "http://127.0.0.1:8888", "port": 8282, "managed": False,
    }}}))
    target = choose(tmp_path, "searxng")
    outbound.isolate()
    await providers.search("only synthetic text", cfg=ToolsConfig(str(tools)).web_search)
    assert outbound.calls == [(target, False)]


@pytest.mark.parametrize("name", ["tavily", "exa", "xai"])
async def test_unavailable_saved_credential_cannot_fall_back_to_another_source(
    tmp_path, provider, disabled, selected, outbound, name,
):
    tools, _ = disabled
    choose(tmp_path, name, save=True)
    outbound.isolate()
    router = SimpleNamespace(credential_pools=SimpleNamespace(leases=lambda key: []),
                             ensure_oauth_fresh=AsyncMock(), _credential_leases=lambda key: [])
    with pytest.raises(RuntimeError, match="credential"):
        await providers.search("held", cfg=ToolsConfig(str(tools)).web_search, router=router)
    assert not outbound.calls
    router.ensure_oauth_fresh.assert_not_awaited()


async def test_saved_credential_checks_its_destination_before_dispatch(
    tmp_path, provider, disabled, selected, outbound,
):
    tools, _ = disabled
    target = choose(tmp_path, "tavily", save=True)
    outbound.isolate()
    lease = SimpleNamespace(secret="fixture-service", base_url="https://changed.invalid")
    router = SimpleNamespace(credential_pools=SimpleNamespace(leases=lambda key: [lease]))
    cfg = ToolsConfig(str(tools))
    with pytest.raises(RuntimeError, match="credential"):
        await providers.search("held", cfg=cfg.web_search, router=router)
    assert not outbound.calls
    lease.base_url = target
    await providers.search("accepted", cfg=cfg.web_search, router=router)
    assert outbound.calls == [(target, True)]


async def test_search_redirect_cannot_retarget_a_reviewed_request(
    tmp_path, provider, disabled, outbound,
):
    tools, _ = disabled
    target = choose(tmp_path, "tavily")
    outbound.isolate()
    outbound.redirect.append(True)
    with pytest.raises(RuntimeError, match="307"):
        await providers.search("stay here", cfg=ToolsConfig(str(tools)).web_search)
    assert outbound.calls == [(target, False)]


async def test_operator_reselection_releases_the_old_search_binding(
    tmp_path, provider, disabled, outbound,
):
    tools, _ = disabled
    target = choose(tmp_path, "exa")
    outbound.isolate()
    cfg = ToolsConfig(str(tools))
    cfg.set_web_search_config({"variant1": {"engines": ["ddg"]}})
    await providers.search("still anonymous", cfg=cfg.web_search)
    assert outbound.calls == [(target, False)]
    cfg.set_web_search_config({"provider": "parallel"})
    reopened = ToolsConfig(str(tools))
    assert "native_choice" not in reopened.web_search
    await providers.search("explicit legacy provider", cfg=reopened.web_search)
    assert outbound.calls == [(target, False), ("https://api.parallel.ai", True)]


async def test_changed_destination_stays_blocked_before_dispatch(
    tmp_path, provider, disabled, outbound,
):
    tools, _ = disabled
    choose(tmp_path, "firecrawl")
    outbound.isolate()
    changed = json.loads(tools.read_bytes())
    changed["web_search"]["firecrawl"]["base_url"] = "https://changed.invalid"
    tools.write_text(json.dumps(changed))
    cfg = ToolsConfig(str(tools))
    with pytest.raises(RuntimeError, match="credential"):
        await providers.search("unverified destination", cfg=cfg.web_search)
    assert not outbound.calls


async def test_changed_key_mode_is_never_inferred_from_a_legacy_account(
    tmp_path, provider, disabled, outbound,
):
    tools, _ = disabled
    target = choose(tmp_path, "tavily")
    outbound.isolate()
    leases = AsyncMock()
    router = SimpleNamespace(credential_pools=SimpleNamespace(leases=leases))
    await providers.search("stay anonymous", cfg=ToolsConfig(str(tools)).web_search, router=router)
    assert outbound.calls == [(target, False)]
    leases.assert_not_called()

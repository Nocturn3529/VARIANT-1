"""P1 web reliability: DDG URL unwrap, shared static search, browser fallbacks."""

from __future__ import annotations

from unittest.mock import AsyncMock, patch

import httpx
import pytest
from web_search import search as metasearch

import tools_web as tools


_DDG_HTML = """
<div class="result">
  <a class="result__a" href="https://example.com/a">Example Result A</a>
  <a class="result__snippet" href="https://example.com/a">First snippet text.</a>
</div>
<div class="result">
  <a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fb&amp;rut=x">Wrapped B</a>
  <a class="result__snippet" href="https://example.com/b">Second snippet text.</a>
</div>
"""


async def _web_search(args):
    return await tools.web_search(args, config={"provider": "variant1"})


def test_normalize_result_url_unwraps_ddg_redirect():
    wrapped = "//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fpage&rut=abc"
    assert metasearch.normalize_url(wrapped) == "https://example.com/page"
    assert metasearch.normalize_url("https://example.com/direct") == "https://example.com/direct"


def test_parse_ddg_unwraps_uddg_and_keeps_direct_links():
    rows = metasearch.parse_ddg_html(_DDG_HTML, 5)
    assert rows == [
        ("Example Result A", "https://example.com/a", "First snippet text."),
        ("Wrapped B", "https://example.com/b", "Second snippet text."),
    ]


@pytest.mark.asyncio
async def test_configured_ddg_retries_on_429_then_succeeds(monkeypatch):
    client = AsyncMock()
    client.post.side_effect = [httpx.Response(429), httpx.Response(200, text=_DDG_HTML)]
    monkeypatch.setattr(metasearch, "_ENGINE_HEALTH", {})
    result = await metasearch._run_engine("ddg", "query", 5, client)
    assert result["attempts"] == client.post.await_count == 2
    assert result["status"] == "healthy"
    assert len(result["rows"]) == 2
    assert result["rows"][1][1] == "https://example.com/b"


@pytest.mark.asyncio
async def test_web_search_uses_configured_provider(monkeypatch):
    async def _fake_search(query, n, cfg=None):
        assert query == "normal"
        return [("Example Result A", "https://example.com/a", "snip")]

    monkeypatch.setattr("web_search.providers.search", _fake_search)
    monkeypatch.setattr("web_search.providers.provider_name", lambda cfg=None: "variant1")
    out = await _web_search({"query": "normal"})
    assert "Example Result A" in out
    assert "provider=variant1" in out
    assert "BEGIN UNTRUSTED WEB_SEARCH" in out


@pytest.mark.asyncio
async def test_web_search_surfaces_provider_config_errors(monkeypatch):
    async def _boom(query, n, cfg=None):
        raise RuntimeError("SearXNG base_url is not set")

    monkeypatch.setattr("web_search.providers.search", _boom)
    with pytest.raises(tools.ToolError, match="SearXNG"):
        await _web_search({"query": "x"})


@pytest.mark.asyncio
async def test_web_search_reads_complete_url_when_static_is_rich():
    rich = "A" * 500

    async def _rich(_url, _max):
        return {"text": rich, "note": "", "final_url": _url, "redirects": [_url]}

    with patch.object(tools, "_static_fetch_result", new=AsyncMock(side_effect=_rich)):
        out = await _web_search({"query": "https://example.com/"})

    assert rich in out


@pytest.mark.asyncio
async def test_web_search_complete_http_url_matches_schema_contract(monkeypatch):
    rich = "HTTP content " * 40

    async def _rich(_url, _max):
        return {"text": rich, "note": "", "final_url": _url, "redirects": [_url]}

    monkeypatch.setattr(tools, "_static_fetch_result", _rich)

    out = await _web_search({"query": "http://example.com/article"})

    assert rich in out
    assert "BEGIN UNTRUSTED WEB_PAGE" in out


@pytest.mark.asyncio
async def test_web_search_accepts_explicit_url_alias_and_rejects_ambiguity(monkeypatch):
    async def _rich(_url, _max):
        return {"text": "explicit URL content", "note": "", "final_url": _url, "redirects": [_url]}

    monkeypatch.setattr(tools, "_static_fetch_result", _rich)

    out = await _web_search({"url": "http://example.com/article"})

    assert "explicit URL content" in out
    assert "BEGIN UNTRUSTED WEB_PAGE" in out
    with pytest.raises(tools.ToolError, match="either 'query' or 'url'"):
        await _web_search({
            "query": "search terms",
            "url": "http://example.com/article",
        })


@pytest.mark.asyncio
async def test_web_search_query_length_is_bounded():
    with pytest.raises(tools.ToolError, match="too long"):
        await _web_search({"query": "q" * (tools.MAX_SEARCH_QUERY_CHARS + 1)})


@pytest.mark.asyncio
async def test_web_search_url_read_is_honest_when_static_is_empty():
    async def _empty(_url, _max):
        return {"text": "", "note": "", "final_url": _url, "redirects": [_url]}

    with patch.object(tools, "_static_fetch_result", new=AsyncMock(side_effect=_empty)):
        out = await _web_search({"query": "https://example.com/"})

    assert "empty body" in out.lower() or "browser.navigate" in out
    assert "BEGIN UNTRUSTED WEB_PAGE" in out


@pytest.mark.asyncio
async def test_web_search_url_read_accepts_mocked_loopback_http(monkeypatch):
    async def _loopback(_url, _max):
        return {"text": "local service response", "note": "", "final_url": _url, "redirects": [_url]}

    monkeypatch.setattr(tools, "_static_fetch_result", _loopback)
    out = await _web_search({"query": "http://127.0.0.1/secret"})

    assert "local service response" in out
    assert "BEGIN UNTRUSTED WEB_PAGE" in out

"""Offline web search policy when switching between native and Python hosts."""

import json
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest

from server_lifespan import start_optional_services
from tools import ToolsConfig, ToolError
from tools_web import search_web
from web_search import providers


@pytest.mark.asyncio
@pytest.mark.parametrize("saved", [
    {"provider": "disabled"}, {"provider": "none"}, {"provider": " DISABLED "},
    {"provider": "variant1", "enabled": False}, {"provider": "searxng", "enabled": False},
])
async def test_disabled_provider_never_dispatches_or_reappears(tmp_path, monkeypatch, saved):
    path = tmp_path / "tools.json"
    path.write_text(json.dumps({"web_search": saved}))
    cfg = ToolsConfig(str(path))
    before = path.read_bytes()
    search = AsyncMock(return_value=[])
    monkeypatch.setattr(providers, "_variant1", search)
    monkeypatch.setattr(providers, "_searxng", search)
    with pytest.raises(ToolError, match="disabled"):
        await search_web("offline", config=cfg.web_search)
    search.assert_not_awaited()
    assert providers.last_search_metadata() == {"provider": "disabled", "result_count": 0}
    status = providers.public_status(cfg.web_search)
    assert status["provider"] == "disabled"
    assert not any(row["active"] for row in status["providers"])
    assert path.read_bytes() == before
    cfg.set_web_search_config({"variant1": {"engines": ["bing"]}})
    assert providers.provider_name(cfg.web_search) == "disabled"
    cfg.set_web_search_config({"provider": "variant1"})
    reopened = ToolsConfig(str(path))
    assert "enabled" not in reopened.web_search
    await search_web("approved", config=reopened.web_search)
    search.assert_awaited_once()


@pytest.mark.asyncio
@pytest.mark.parametrize("enabled", [False, True])
async def test_disabled_search_does_not_start_a_managed_service(enabled):
    lifecycle = SimpleNamespace(detect_hardware=AsyncMock(return_value={"tier": "fixture"}),
                                check_orphaned_task=AsyncMock())
    runtime = SimpleNamespace(lifecycle=lifecycle)
    host = SimpleNamespace(
        require_runtime=lambda: runtime,
        tools_cfg=SimpleNamespace(web_search={"provider": "searxng", "enabled": enabled,
                                              "searxng": {"autostart": True}}),
        searxng=SimpleNamespace(configure=Mock(), ensure_started_if_autostart=AsyncMock(),
                                ready=True, base_url="http://127.0.0.1:8888", autostart=True,
                                docker_available=lambda: False),
    )
    await start_optional_services(host)
    assert host.searxng.ensure_started_if_autostart.await_count == int(enabled)

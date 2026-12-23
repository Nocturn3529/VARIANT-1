"""Reading saved search settings must not probe an instance or inspect its containers."""

from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from web_search.searxng import SearxngServer
from ws_dispatch import HANDLERS


@pytest.fixture
def server(tmp_path, monkeypatch):
    def make(base_url, **options):
        manager = SearxngServer({"base_url": base_url, **options}, data_dir=str(tmp_path))
        monkeypatch.setattr(manager, "runtime_path", lambda: None)
        monkeypatch.setattr(manager, "_wait_healthy", AsyncMock(return_value=True))
        monkeypatch.setattr(manager, "_owned_containers", AsyncMock(return_value=[]))
        monkeypatch.setattr(manager, "_run_cli", AsyncMock(side_effect=AssertionError))
        return manager

    return make


@pytest.mark.asyncio
@pytest.mark.parametrize("warm", [False, True])
async def test_settings_read_returns_saved_state_without_probing(server, warm):
    manager = server("http://127.0.0.1:8989", managed=True)
    manager.ready = warm
    socket = SimpleNamespace(send_json=AsyncMock())
    host = SimpleNamespace(searxng=manager)
    for _ in range(2):
        await HANDLERS["searxng:status"](host, socket, None, {"type": "searxng:status"})
        assert socket.send_json.await_args.args == ({"type": "searxng:status", **manager.public_status()},)
        assert manager.ready is warm
    manager._wait_healthy.assert_not_awaited()
    manager._owned_containers.assert_not_awaited()
    manager._run_cli.assert_not_awaited()


@pytest.mark.asyncio
@pytest.mark.parametrize("url,managed,autostart", [
    ("http://127.0.0.1:8989", True, False),
    ("http://127.0.0.1:8989", False, True),
    ("https://search.invalid/custom", True, True),
])
async def test_unmanaged_or_inactive_startup_is_passive(server, url, managed, autostart):
    manager = server(url, managed=managed, autostart=autostart)
    await manager.ensure_started_if_autostart()
    manager._wait_healthy.assert_not_awaited()
    manager._owned_containers.assert_not_awaited()
    manager._run_cli.assert_not_awaited()
    assert not manager.ready and manager._autostart_task is None


@pytest.mark.asyncio
async def test_managed_local_startup_remains_explicit(server):
    manager = server("http://127.0.0.1:8989", autostart=True, managed=True)
    await manager.ensure_started_if_autostart()
    manager._wait_healthy.assert_awaited_once()
    manager._owned_containers.assert_awaited_once()
    manager._run_cli.assert_not_awaited()
    assert manager.ready

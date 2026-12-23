"""Rollback starts from the saved catalog and never discovers an unapproved folder."""

from unittest.mock import AsyncMock, Mock

import pytest

from extensions.runtime_v2 import create_extension_v2_runtime
from tests.test_rust_host import BINARY, native_session, running
from tests.test_rust_host_extensions import PACKAGE, skill
from tests.test_rust_host_plugin_review import saved
from tests.test_rust_host_plugin_sources import install, sources


def services(profile):
    runtime = create_extension_v2_runtime(
        str(profile / "data"), plugin_sources=[str(profile / "config/plugins")],
        environment_builder=Mock(side_effect=AssertionError("unexpected plugin build")),
    )
    runtime.workers.start = AsyncMock()
    runtime.workers.shutdown = AsyncMock()
    runtime.mcp.reconnect_all = AsyncMock(return_value={})
    runtime.mcp.disconnect_all = AsyncMock()
    return runtime


async def start_from_catalog(runtime):
    original = runtime.rescan
    runtime.rescan = Mock(wraps=original)
    try:
        state = await runtime.start()
        assert state["started"] is True
        assert await runtime.start() == state
        runtime.rescan.assert_not_called()
        runtime.workers.start.assert_awaited_once()
        runtime.mcp.reconnect_all.assert_awaited_once()
        runtime.packages.environment_builder.assert_not_called()
        return state["installed"]
    finally:
        runtime.rescan = original
        await runtime.shutdown()


@pytest.mark.asyncio
@pytest.mark.parametrize("mode", ["new", "enabled", "disabled", "pinned"])
async def test_python_start_keeps_installed_state_without_scanning_local_folders(tmp_path, mode):
    runtime = services(tmp_path)
    skill(tmp_path / "config/plugins/Demo", "2.0.0")
    if mode != "new":
        runtime.packages.install(skill(tmp_path / "installed"), activate=mode != "disabled")
    if mode == "pinned":
        runtime.packages.pin("demo-chat", PACKAGE)
    original, catalog = runtime.plugins(), saved(tmp_path)
    fresh = services(tmp_path)
    assert await start_from_catalog(fresh) == original
    assert saved(tmp_path) == catalog
    changes = fresh.rescan()
    assert changes["discovered"] == 1 and not changes["errors"]
    assert changes["installed"] == int(mode == "new")
    assert changes["updated"] == int(mode != "new")
    latest, = fresh.plugins()
    assert latest["version"] == "2.0.0" and latest["active"] is (mode != "disabled")
    assert saved(tmp_path)["pin"] == catalog["pin"]


@pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
@pytest.mark.asyncio
@pytest.mark.parametrize("approved", [False, True])
async def test_native_plugin_review_is_preserved_across_python_restart(tmp_path, approved):
    skill(tmp_path / "config/plugins/Demo")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            install(ws, chat, sources(ws, chat), "choose", approved=approved)
        host.shutdown()
    before = saved(tmp_path)
    rows = await start_from_catalog(services(tmp_path))
    assert len(rows) == int(approved)
    assert not any(row["active"] for row in rows)
    assert saved(tmp_path) == before
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            view = sources(ws, native_session(ws))
            assert view["unchanged"] == int(approved)
            assert len(view["items"]) == int(not approved)
            assert saved(tmp_path) == before
        host.shutdown()

"""A Rust search choice must survive a Python startup at the same address."""

import json
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from server_lifespan import start_optional_services
from tests.test_rust_host import BINARY, native_session, running
from tests.test_rust_host_search_choices import item, read, select
from tests.test_rust_host_searxng import endpoint
from tools import ToolsConfig
from web_search.searxng import SearxngServer


URL = "http://127.0.0.1:9981"


async def startup(path, monkeypatch, block, *, reviewed=True, origin=URL):
    search = {"provider": "searxng", "searxng": block}
    if reviewed:
        search["native_choice"] = {
            "provider": "searxng", "origins": [origin], "access": "anonymous",
            "managed": True, "autostart": True,
        }
    path.write_text(json.dumps({"web_search": search}))
    return await reopen(path, monkeypatch)


async def reopen(path, monkeypatch):
    saved = path.read_bytes()
    cfg = ToolsConfig(str(path))
    manager = SearxngServer(cfg.web_search["searxng"], data_dir=str(path.parent))
    probes = []

    async def healthy(*_):
        probes.append(manager.base_url)
        return True

    monkeypatch.setattr(manager, "_wait_healthy", healthy)
    monkeypatch.setattr(manager, "_owned_containers", AsyncMock(return_value=[]))
    monkeypatch.setattr(manager, "_run_cli", AsyncMock(side_effect=AssertionError))
    monkeypatch.setattr(manager, "runtime_path", lambda: None)
    lifecycle = SimpleNamespace(detect_hardware=AsyncMock(return_value={"tier": "fixture"}),
                                check_orphaned_task=AsyncMock())
    host = SimpleNamespace(require_runtime=lambda: SimpleNamespace(lifecycle=lifecycle),
                           tools_cfg=cfg, searxng=manager)
    await start_optional_services(host)
    manager._run_cli.assert_not_awaited()
    assert manager._owned_containers.await_count == len(probes)
    assert path.read_bytes() == saved
    return probes


@pytest.mark.asyncio
@pytest.mark.parametrize("origin", [URL, "http://[::1]:9982"])
async def test_custom_startup_address_survives_fresh_default_fields(tmp_path, monkeypatch, origin):
    probes = await startup(tmp_path / "tools.json", monkeypatch, {
        "base_url": origin, "autostart": True, "managed": True,
    }, origin=origin)
    assert probes == [origin]


@pytest.mark.asyncio
@pytest.mark.parametrize("changes", [
    {"port": 8888},
    {"host": "localhost"},
    {"host": "0.0.0.0"},
    {"base_url": URL + "/path"},
    {"base_url": URL + "?query"},
    {"base_url": "http://127.0.0.1:9013"},
    {"managed": "false"},
    {"autostart": "false"},
])
async def test_inconsistent_settings_cannot_start_a_different_service(tmp_path, monkeypatch, changes):
    probes = await startup(tmp_path / "tools.json", monkeypatch, {
        "base_url": URL, "autostart": True, "managed": True, **changes,
    })
    assert not probes


@pytest.mark.asyncio
@pytest.mark.parametrize("options,expected", [
    ({}, "http://127.0.0.1:8888"),
    ({"port": 9981}, URL),
    ({"host": "::1", "port": "9982"}, "http://[::1]:9982"),
])
async def test_legacy_startup_keeps_local_defaults_and_ports(tmp_path, monkeypatch, options, expected):
    probes = await startup(tmp_path / "tools.json", monkeypatch, {"autostart": True, **options}, reviewed=False)
    assert probes == [expected]


@pytest.mark.asyncio
@pytest.mark.parametrize("missing", ["base_url", "managed", "autostart"])
async def test_native_startup_cannot_inherit_a_missing_setting(tmp_path, monkeypatch, missing):
    origin = "http://127.0.0.1:8888"
    block = {"base_url": origin, "autostart": True, "managed": True}
    del block[missing]
    probes = await startup(tmp_path / "tools.json", monkeypatch, block, origin=origin)
    assert not probes


def test_saving_a_new_address_drops_old_runtime_overrides(tmp_path):
    path = tmp_path / "tools.json"
    config = ToolsConfig(str(path))
    assert config.web_search["searxng"]["port"] == 8888
    config.set_web_search_config({"searxng": {"base_url": URL}})
    reopened = ToolsConfig(str(path)).web_search["searxng"]
    assert SearxngServer(reopened, data_dir=str(tmp_path)).base_url == URL


@pytest.mark.skipif(not BINARY, reason="requires a native Rust host")
def test_real_saved_choice_reopens_on_the_reviewed_port_only(tmp_path, endpoint, monkeypatch):
    import asyncio

    url, requests, path = endpoint
    doc = json.loads(path.read_bytes())
    doc["web_search"]["searxng"].update(managed=True, autostart=True)
    path.write_text(json.dumps(doc))
    with running(tmp_path, mode="native-trial") as host, host.ws() as ws:
        native_session(ws)
        choices = read(ws)
        option = item(choices, "searxng")
        assert option["origins"] == [url] and option["managed"] and option["autostart"]
        select(ws, choices, "searxng")
        host.shutdown()
    assert not requests
    assert asyncio.run(reopen(path, monkeypatch)) == [url]
    doc = json.loads(path.read_bytes())
    doc["web_search"]["searxng"]["port"] = 9898 if url.endswith(":9888") else 9888
    path.write_text(json.dumps(doc))
    assert not asyncio.run(reopen(path, monkeypatch))
    assert not requests

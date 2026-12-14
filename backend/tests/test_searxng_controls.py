"""Review the displayed service on one connection using only a simulated runtime."""

import json
import re
from types import SimpleNamespace
from unittest.mock import AsyncMock
from uuid import uuid4

import httpx
import pytest

from tests.test_searxng_server import FakeRuntime
from tools import ToolsConfig
from web_search import controls
from web_search.searxng import SearxngServer
from ws_dispatch import HANDLERS


pytestmark = pytest.mark.asyncio
BASE = "http://127.0.0.1:9888"


@pytest.fixture
def service(tmp_path, monkeypatch):
    config = tmp_path / "tools.json"
    config.write_text(json.dumps({"web_search": {"provider": "searxng", "searxng": {
        "base_url": BASE, "managed": True, "autostart": False,
    }}}))
    cfg = ToolsConfig(str(config))
    manager = SearxngServer(cfg.web_search["searxng"], data_dir=str(tmp_path))
    runtime = FakeRuntime("docker", tmp_path)
    runtime.use(manager, monkeypatch)
    manager._wait_healthy = AsyncMock(return_value=False)
    srv = SimpleNamespace(
        tools_cfg=cfg, searxng=manager, config=config, runtime=runtime, hub=SimpleNamespace(broadcast=AsyncMock()),
        require_runtime=lambda: SimpleNamespace(tool_settings=SimpleNamespace(state=lambda: {"type": "tools"})),
        socket=SimpleNamespace(send_json=AsyncMock()),
    )
    return srv


async def send(srv, *, verb="status", socket=None, role="main", viewed="chat", **fields):
    ws = socket or srv.socket
    msg = {"type": "searxng:" + verb, "request_id": uuid4().hex, **fields}
    await HANDLERS[msg["type"]](srv, ws, SimpleNamespace(view_role=role, viewed_session_id=viewed), msg)
    reply, = ws.send_json.await_args.args
    assert reply["type"] == "searxng:status" and reply["request_id"] == msg["request_id"]
    assert "fixture-private" not in json.dumps(reply)
    return reply


async def review(srv, action):
    response = await send(srv, review=action, expected_base_url=BASE)
    assert response["ok"] and response["operation"] == "review"
    assert response["action"] == action and response["base_url"] == BASE
    assert 0 < response["expires_in_ms"] <= 120_000
    assert re.fullmatch("[a-f0-9]{64}", response["review_id"])
    return {"verb": action if action != "check" else "status", "review_id": response["review_id"],
            "expected_base_url": BASE, "approved": True}


async def test_start_and_stop_use_checked_service_without_pulling_or_repeating(service):
    initial = await send(service, passive=True)
    assert initial["allowed_actions"] == ["check", "start"] and not initial["ready"]
    assert (await send(service, verb="start"))["error"]
    pending = await review(service, "start")
    declined = await send(service, **(pending | {"approved": False}))
    assert declined["ok"] and not declined["approved"]
    assert not (await send(service, **pending))["ok"]
    assert not service.runtime.calls
    service.searxng._wait_healthy.assert_not_awaited()
    pending = await review(service, "start")
    assert not (await send(service, socket=SimpleNamespace(send_json=AsyncMock()), **pending))["ok"]
    service.searxng._wait_healthy.side_effect = [False, True]
    started = await send(service, **pending)
    assert started["ok"] and started["approved"] and started["owned"] and started["running"]
    assert started["review_id"] == pending["review_id"]
    assert started["allowed_actions"] == ["check", "stop"]
    assert not (await send(service, **pending))["ok"]
    run, = [row for row in service.runtime.calls if row[0] == "run"]
    assert "--pull=never" in run
    stopped = await send(service, **await review(service, "stop"))
    assert stopped["ok"] and not stopped["owned"] and not stopped["running"]
    assert [row for row in service.runtime.calls if row[0] == "stop"] == [["stop", "a" * 64]]
    assert service.hub.broadcast.await_count == 2


@pytest.mark.parametrize("change", ["manager", "file", "record", "busy", "expiry", "alter", "scope", "view", "reopen"])
async def test_changed_authority_cannot_launch_or_be_replayed(service, change, monkeypatch):
    pending = await review(service, "start")
    attempt = dict(pending)
    if change == "manager":
        await service.searxng.reconfigure({"base_url": "http://127.0.0.1:9889"})
        await service.searxng.reconfigure({"base_url": BASE})
    if change == "file":
        service.config.write_text("{}")
    if change == "record":
        service.searxng._cid_dir.mkdir(parents=True)
        (service.searxng._cid_dir / "docker.cid").write_text("c" * 64)
    if change == "busy":
        await service.searxng._start_lock.acquire()
    if change == "expiry":
        monkeypatch.setattr(controls, "time", SimpleNamespace(monotonic=lambda: float("inf")))
    if change == "alter":
        attempt["expected_base_url"] = BASE + "/fixture-private"
    if change == "scope":
        attempt["role"] = "detached_chat"
    if change == "view":
        attempt["viewed"] = "other"
    if change == "reopen":
        await send(service, passive=True)
    assert not (await send(service, **attempt))["ok"]
    if change == "busy":
        service.searxng._start_lock.release()
    assert not (await send(service, **pending))["ok"]
    service.searxng._wait_healthy.assert_not_awaited()
    assert not service.runtime.calls


async def test_file_change_between_local_check_and_start_cannot_dispatch(service):
    pending = await review(service, "start")

    async def edit(*_):
        service.config.write_text("{}")
        return False

    service.searxng._wait_healthy = edit
    assert not (await send(service, **pending))["ok"]
    assert not service.runtime.calls


async def test_active_service_requires_separate_stop_before_address_edit(service):
    service.searxng._wait_healthy.side_effect = [False, True]
    assert (await send(service, **await review(service, "start")))["ok"]
    message = {"type": "web_search:set", "request_id": "edit", "searxng": {"base_url": BASE + "/new"}}
    before = service.config.read_bytes()
    await HANDLERS["web_search:set"](service, service.socket, None, message)
    assert service.socket.send_json.await_args.args[0]["type"] == "tools:rejected"
    assert service.config.read_bytes() == before
    assert not any(call[0] == "stop" for call in service.runtime.calls)


@pytest.mark.parametrize("mode", ["ready", "redirect", "oversize", "wrong-schema"])
async def test_manual_check_reads_only_local_config_once(service, monkeypatch, mode):
    seen = []

    def handle(request):
        seen.append((str(request.url), request.headers.get("Authorization")))
        if mode == "redirect":
            return httpx.Response(307, headers={"Location": BASE + "/search"})
        if mode == "oversize":
            return httpx.Response(200, json={"version": "a" * (1 << 20), "engines": []})
        if mode == "wrong-schema":
            return httpx.Response(200, json={"results": []})
        return httpx.Response(200, json={"version": "ok", "engines": []})

    client = httpx.AsyncClient

    def offline(**kwargs):
        assert not kwargs["trust_env"] and not kwargs["follow_redirects"]
        return client(transport=httpx.MockTransport(handle), **kwargs)

    monkeypatch.setattr(httpx, "AsyncClient", offline)
    del service.searxng._wait_healthy
    pending = await review(service, "check")
    assert not seen
    state = await send(service, **pending)
    assert state["ok"] and state["ready"] == (mode == "ready")
    assert seen == [(BASE + "/config", None)]
    assert not service.runtime.calls

from __future__ import annotations

from types import SimpleNamespace

import pytest

import ws_dispatch


class _Socket:
    def __init__(self):
        self.messages = []

    async def send_json(self, value):
        self.messages.append(value)


def test_extension_and_mcp_websocket_families_are_registered():
    assert {
        "extension-v2:list", "extension-v2:rescan", "extension-v2:set-enabled",
        "extension-v2:package", "mcp-v2:invoke",
    } <= set(ws_dispatch.HANDLERS)


def test_retired_panel_protocols_stay_deleted():
    assert {
        "artifact:list", "artifact:create", "artifact:publish",
        "browser-fabric:open", "browser-fabric:observe", "browser-fabric:action",
        "desktop-fabric:catalog", "desktop-fabric:observe", "desktop-fabric:act",
        "review:snapshot", "review:discover", "review:start", "review:files",
    }.isdisjoint(ws_dispatch.HANDLERS)


@pytest.mark.asyncio
async def test_extension_package_key_survives_native_handoff(tmp_path):
    from work_fabric.service import WorkService

    work = WorkService.open(str(tmp_path / "work.sqlite3"))
    host = SimpleNamespace(require_runtime=lambda: SimpleNamespace(work=work))
    handler = ws_dispatch.HANDLERS["extension-v2:package"]
    socket = _Socket()
    native = work.jobs.create(
        "extension.package.native.v2", owner_kind="extension", owner_id="local.demo",
        scope={"chat_id": "before"}, idempotency_key="missing-ack",
        input_manifest={"action": "update", "source": "private-native-source"},
    )

    async def submit(chat, key):
        await handler(host, socket, SimpleNamespace(viewed_session_id=chat), {
            "type": "extension-v2:package", "request_id": "missing-ack",
            "action": "update", "source": "other-source", "package_id": "local.demo",
            "idempotency_key": key,
        })
        return socket.messages[-1]

    for chat, key in (("before", "   "), ("after", " missing-ack ")):
        reply = await submit(chat, key)
        assert reply["type"] == "extension-v2:rejected"
        assert reply["reason_code"] == "WorkConflict" and "result" not in reply
        assert "private-native-source" not in reply["error"]
    assert work.jobs.list() == [native]
    created = await submit("before", "another")
    assert created["type"] == "extension-v2:accepted"
    assert await submit("before", " another ") == created
    assert len(work.jobs.list()) == 2 and work.jobs.require(native.job_id) == native


@pytest.mark.asyncio
async def test_mcp_v2_server_command_owns_list_reconnect_and_remove():
    class Mcp:
        def __init__(self):
            self.calls = []

        def configured(self):
            return [{"server_id": "demo", "spec": {"transport": "stdio"},
                     "status": "configured"}]

        def status(self, server_id):
            return {"server_id": server_id, "status": "disconnected"}

        async def reconnect(self, server_id):
            self.calls.append(("reconnect", server_id))
            return {"server_id": server_id, "status": "connected"}

        async def remove(self, server_id):
            self.calls.append(("remove", server_id))
            return True

    mcp = Mcp()
    host = SimpleNamespace(require_runtime=lambda: SimpleNamespace(
        extensions=SimpleNamespace(mcp=mcp),
    ))
    socket = _Socket()
    session = SimpleNamespace()
    handler = ws_dispatch.HANDLERS["mcp-v2:server"]

    await handler(host, socket, session, {
        "type": "mcp-v2:server", "request_id": "mcp-list", "action": "list",
    })
    assert socket.messages[-1]["result"] == [{
        "server_id": "demo", "spec": {"transport": "stdio"},
        "status": "disconnected",
    }]

    for action in ("reconnect", "remove"):
        await handler(host, socket, session, {
            "type": "mcp-v2:server", "request_id": f"mcp-{action}",
            "action": action, "server_id": "demo",
        })

    assert mcp.calls == [("reconnect", "demo"), ("remove", "demo")]
    assert socket.messages[-1]["result"] == {
        "server_id": "demo", "status": "removed", "removed": True,
    }

"""The trial can inspect a copied registry without starting a saved connector."""

import json
import sys

import pytest

from tests.host.test_host import BINARY, finish, frame, native_session, provider, running, submit, worker_reply
from tests.chat.test_conclusion import effects
from tests.tools.test_extensions import command
from tests.integrations.test_mcp import SERVER, approval

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def test_trial_search_cannot_start_installed_stdio_and_keeps_interactive_python(tmp_path, provider, effects):
    pid = tmp_path / "pid"
    code = """
print("ordinary-python", 7 * 6)
try:
    connectors.search(server_id="echo-local", kind="tool")
except Exception as error:
    print("connector-refused", error)
else:
    print("connector-contacted")
"""
    for mode, ticket in (("native-trial", "paused"), ("native", "regular")):
        with running(tmp_path, mode=mode) as host:
            with host.ws() as ws:
                sid = native_session(ws)
                assert not pid.exists() and not effects.exists()
                ws.send(json.dumps({"type": "tools:get", "request_id": "inventory"}))
                inventory = frame(ws, "tools", request_id="inventory")
                flags = {row["name"]: row for row in inventory["items"]}
                assert flags["connectors"]["available"] is (mode == "native")
                if mode == "native-trial":
                    assert flags["connectors"]["disabled_reason"] == "trial_profile"
                assert not pid.exists()
                provider.tool = {"category": "operate", "code": code}
                submit(ws, sid, ticket, "inspect the synthetic fixture")
                finish(ws, sid, ticket)
                result = worker_reply(provider)
                assert result["status"] == "ok" and "ordinary-python 42" in result["text"]
                if mode == "native-trial":
                    assert not pid.exists(), result["text"]
                    assert "connector-refused" in result["text"]
                else:
                    assert pid.exists() and "connector-contacted" in result["text"]
                assert not effects.exists()
            host.shutdown()


def test_trial_preserves_saved_mcp_configuration_without_live_actions(tmp_path):
    path = tmp_path / "fixture.py"
    path.write_text(SERVER, encoding="utf-8")
    pid = tmp_path / "pid"
    spec = {"command": [sys.executable, "-I", "-B", "-u", str(path)], "transport": "stdio"}

    def server(action, *, reject=False, **fields):
        return command(ws, "mcp.server", f"control-{action}", reject=reject,
                       action=action, chat_id=sid, server_id="demo", **fields)

    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            preview = server("preview", spec=spec)
            digest = preview["spec_digest"]
            owner = {"spec": spec, **approval(preview)}
            assert not pid.exists()
            assert server("connect", **owner)["status"] == "connected"
            assert pid.exists()
            row, = command(ws, "mcp.catalog", "regular", chat_id=sid)
        host.shutdown()
    pid.unlink()

    with running(tmp_path, mode="native-trial") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            assert server("preview")["spec_digest"] == digest
            assert server("preview", spec=spec)["spec_digest"] == digest
            current, = server("list")
            assert current["server_id"] == "demo" and current["status"] == "disconnected"
            assert server("status")["status"] == "disconnected"
            assert command(ws, "mcp.catalog", "cached", chat_id=sid) == []
            assert not pid.exists()
            for action, fields in (
                ("reconnect", {"approved_spec_digest": digest}),
                ("connect", owner), ("ping", {}), ("refresh", {}), ("disconnect", {}), ("remove", {}),
            ):
                assert server(action, reject=True, **fields)["reason_code"] == "PermissionError"
            for choice in ({"preview": True}, {"approved_invoke_digest": "a" * 64}):
                reject = command(ws, "mcp.invoke", "trial", reject=True, chat_id=sid, lease=row["lease"],
                                 operation="call", arguments={"text": "blocked"}, **choice)
                assert reject["reason_code"] == "PermissionError"
            assert server("list") == [current] and server("preview")["spec_digest"] == digest
        host.shutdown()
    assert not pid.exists() and not (tmp_path / "effects").exists()

    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            preview = server("preview")
            assert preview["spec_digest"] == digest and not pid.exists()
            assert server("reconnect", **approval(preview))["status"] == "connected"
            assert pid.exists()
            assert server("remove")["removed"]
        host.shutdown()

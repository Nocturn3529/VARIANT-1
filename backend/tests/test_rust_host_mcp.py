"""Isolated main-window approvals, launcher ownership and MCP receipt recovery."""

import json
import sys
import time

import psutil
import pytest

from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_extensions import command


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


SERVER = r"""
import json, os, pathlib, sys
root = pathlib.Path(__file__).parent
(root / "pid").write_text(str(os.getpid()))
for line in sys.stdin.buffer:
    request = json.loads(line)
    if "id" not in request:
        continue
    method = request["method"]
    if method == "initialize":
        result = {"protocolVersion": "2025-06-18", "serverInfo": {"name": "fixture", "version": "1"},
                  "capabilities": {"tools": {}}}
    elif method == "tools/list":
        result = {"tools": [{"name": "echo", "description": "Local echo", "inputSchema": {
            "type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}}]}
    elif method == "tools/call":
        value = request["params"]["arguments"]["text"]
        with (root / "effects").open("a", encoding="utf-8") as out:
            out.write(value + "\n")
        result = {"content": [{"type": "text", "text": value}]}
    elif method == "ping":
        result = {}
    else:
        raise AssertionError(method)
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
"""


def test_native_scoped_operator_and_receipts(tmp_path):
    source = tmp_path / "stdio.py"
    source.write_text(SERVER, encoding="utf-8")
    effects = tmp_path / "effects"
    pidpath = tmp_path / "pid"
    spec = {"command": [sys.executable, "-I", "-B", "-u", str(source)], "transport": "stdio"}
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)

        def server(action, *, reject=False, **kwargs):
            return command(ws, "mcp.server", "req-" + action, chat_id=sid, action=action, server_id="demo",
                           reject=reject, **kwargs)

        assert server("list") == []
        preview = server("preview", spec=spec)
        digest = preview["spec_digest"]
        assert len(digest) == 64
        for invalid in ({"spec": spec}, {"spec": spec, "approved_spec_digest": "wrong"},
                        {"spec": {**spec, "command": spec["command"] + ["change"]},
                         "approved_spec_digest": digest}):
            server("connect", reject=True, **invalid)
        owner = {"spec": spec, "approved_spec_digest": digest}
        server("connect", reject=True, cwd=str(tmp_path), **owner)
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
            frame(detached, "hello")
            command(detached, "mcp.server", "d", reject=True, chat_id=sid, server_id="demo",
                    action="connect", **owner)
        assert not pidpath.exists()
        assert server("connect", **owner)["status"] == "connected"
        assert command(ws, "status", "live", chat_id=sid)["mcp"][0]["status"] == "connected"
        assert server("ping")["ok"]
        assert str(source) not in json.dumps(server("list"))
        pid = int(pidpath.read_text())
        catalog = command(ws, "mcp.catalog", "search", chat_id=sid, kind="tool")
        assert len(catalog) == 1
        lease = catalog[0]["lease"]
        request = {"lease": lease, "arguments": {"text": "receipt"}, "operation": "call",
                   "mcp_request_id": "attempt", "chat_id": sid}

        def invoke(*, rid="i1", reject=False, **changes):
            return command(ws, "mcp.invoke", rid, reject=reject, **{**request, **changes})

        invoke(reject=True)
        approval = {"approved_invoke_digest": invoke(preview=True)["invoke_digest"]}
        for change in ({"rid": "i2"}, {"arguments": {"text": "other"}}, {"mcp_request_id": "other"},
                       {"lease": {**lease, "name": "other"}}, {"operation": "read_resource"}):
            invoke(reject=True, **approval, **change)
        assert not effects.exists()
        original = invoke(**approval)
        assert "receipt" in json.dumps(original)
        assert invoke(**approval) == original
        ws.send('{"type":"chat:session:new","request_id":"new"}')
        other = frame(ws, "chat:session")["navigation"]["effective_id"]
        assert command(ws, "mcp.catalog", "look", chat_id=other) == []
        assert command(ws, "status", "other", chat_id=other)["mcp"][0]["status"] == "disconnected"
        invoke(reject=True, **approval)
        invoke(reject=True, chat_id=other, **approval)
        ws.send(json.dumps({"type": "chat:session:switch", "id": sid, "request_id": "back"}))
        assert frame(ws, "chat:session")["session"]["id"] == sid
        assert server("disconnect")["status"] == "disconnected"
        assert command(ws, "status", "gone", chat_id=sid)["mcp"] == server("list") == []
        assert server("preview")["spec_digest"] == digest
        assert server("reconnect", approved_spec_digest=digest)["status"] == "connected"
        assert command(ws, "status", "reconnected", chat_id=sid)["mcp"][0]["status"] == "connected"
        invoke(reject=True, **approval)
        assert server("remove")["removed"]
        assert not server("list")
        assert effects.read_text().splitlines() == ["receipt"]
    limit = time.monotonic() + 3
    while psutil.pid_exists(pid) and time.monotonic() < limit:
        time.sleep(.02)
    assert not psutil.pid_exists(pid)


def test_direct_credentials_only_follow_one_approved_generation(tmp_path):
    import hashlib
    import secrets

    source = tmp_path / "stdio.py"
    source.write_text(SERVER.replace(
        'for line in sys.stdin.buffer:',
        '''import hashlib
with (root / "observed").open("a", encoding="ascii") as out:
    out.write(hashlib.sha256(os.environ["FIXTURE_TOKEN"].encode()).hexdigest() + chr(10))
for line in sys.stdin.buffer:'''), encoding="utf-8")
    observed = tmp_path / "observed"
    spec = {"command": [sys.executable, "-I", "-B", "-u", str(source)], "transport": "stdio",
            "credential_refs": {"env": {"FIXTURE_TOKEN": "private-ref"}}}
    one, two = [secrets.token_hex(22) for _ in range(2)]
    replies = []

    def server(action, *, reject=False, **kwargs):
        response = command(ws, "mcp.server", "request-" + str(len(replies)), action=action, chat_id=sid,
                           server_id="demo", reject=reject, **kwargs)
        replies.append(response)
        return response

    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        digest = server("preview", spec=spec)["spec_digest"]
        reviewed = {"spec": spec, "approved_spec_digest": digest}
        values = {"private-ref": one}
        server("preview", spec=spec, credential_values=values, reject=True)
        for invalid in ({"unknown": one}, {"private-ref": one, "other": two}, {"private-ref": ""}):
            server("connect", credential_values=invalid, reject=True, **reviewed)
        changed = {**spec, "command": spec["command"] + ["other"]}
        server("connect", spec=changed, approved_spec_digest=digest, credential_values=values, reject=True)
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as other:
            frame(other, "hello")
            command(other, "mcp.server", "denied", action="connect", chat_id=sid, server_id="demo",
                    credential_values=values, reject=True, **reviewed)
        assert not observed.exists()
        first = server("connect", credential_values=values, **reviewed)
        assert first["status"] == "connected" and server("ping")["ok"]
        server("list")
        server("reconnect", approved_spec_digest=digest, reject=True)
        assert len(observed.read_text().splitlines()) == 1
        second = server("connect", credential_values={"private-ref": two}, **reviewed)
        assert second["generation"] > first["generation"] and server("ping")["ok"]
        server("disconnect")
        server("connect", reject=True, **reviewed)
        host.shutdown()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        server("reconnect", approved_spec_digest=digest, reject=True)
        host.shutdown()
    assert observed.read_text().splitlines() == [hashlib.sha256(value.encode()).hexdigest() for value in (one, two)]
    for value in (one, two):
        assert value not in json.dumps(replies)
        for path in tmp_path.rglob("*"):
            if path.is_file() and not path.is_symlink():
                assert value.encode() not in path.read_bytes(), path

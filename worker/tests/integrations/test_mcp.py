"""Isolated main-window approvals, launcher ownership and MCP receipt recovery."""

import json
import sqlite3
import sys
import time
from contextlib import closing

import psutil
import pytest

from tests.host.test_host import BINARY, frame, native_session, running
from tests.tools.test_extensions import command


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


def approval(preview):
    assert len(preview["review_id"]) == 48 and 0 < preview["remaining_ms"] <= 120_000
    digest = "invoke_digest" if "invoke_digest" in preview else "spec_digest"
    return {"approved_" + digest: preview[digest], "review_id": preview["review_id"], "approved": True}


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
        owner = {"spec": spec, **approval(preview)}
        server("connect", reject=True, **{**owner, "spec": {**spec, "command": spec["command"] + ["other"]}})
        server("connect", reject=True, cwd=str(tmp_path), **owner)
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
            frame(detached, "hello")
            command(detached, "mcp.server", "d", reject=True, chat_id=sid, server_id="demo",
                    action="connect", **owner)
        assert not pidpath.exists()
        assert server("connect", **owner)["status"] == "connected"
        server("connect", reject=True, **owner)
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
        for args in ({"text": True}, {"text": None}, {}, {"text": "a", "extra": True}):
            invoke(preview=True, arguments=args, reject=True)
        declined = approval(invoke(preview=True))
        invoke(reject=True, **{**declined, "approved": False})
        invoke(reject=True, **declined)
        preview = invoke(preview=True)
        grant = approval(preview)
        invoke(approved_invoke_digest=preview["invoke_digest"], approved=True, reject=True)
        invoke(**{**grant, "review_id": "0" * 48}, reject=True)
        with host.ws() as other:
            assert native_session(other) == sid
            command(other, "mcp.invoke", "i1", reject=True, **request, **grant)
        for change in ({"rid": "i2"}, {"arguments": {"text": "other"}}, {"mcp_request_id": "other"},
                       {"lease": {**lease, "name": "other"}}, {"operation": "read_resource"}):
            invoke(reject=True, **grant, **change)
        assert not effects.exists()
        original = invoke(**grant)
        assert "receipt" in json.dumps(original)
        assert invoke(**grant) == original
        invoke(reject=True, rid="i2", **grant)
        invoke(reject=True, mcp_request_id="different", **grant)
        assert effects.read_text().splitlines() == ["receipt"]
        ws.send('{"type":"chat:session:new","request_id":"new"}')
        other = frame(ws, "chat:session")["navigation"]["effective_id"]
        assert command(ws, "mcp.catalog", "look", chat_id=other) == []
        assert command(ws, "status", "other", chat_id=other)["mcp"][0]["status"] == "disconnected"
        invoke(reject=True, **grant)
        invoke(reject=True, chat_id=other, **grant)
        ws.send(json.dumps({"type": "chat:session:switch", "id": sid, "request_id": "back"}))
        assert frame(ws, "chat:session")["session"]["id"] == sid
        stale = approval(server("preview"))
        with host.ws() as second:
            assert native_session(second) == sid
            assert command(second, "mcp.server", "disconnect", chat_id=sid, server_id="demo",
                           action="disconnect")["status"] == "disconnected"
        server("reconnect", reject=True, **stale)
        assert command(ws, "status", "gone", chat_id=sid)["mcp"] == server("list") == []
        reviewed = server("preview")
        assert reviewed["spec_digest"] == digest
        assert server("reconnect", **approval(reviewed))["status"] == "connected"
        invoke(reject=True, preview=True)
        new_lease = command(ws, "mcp.catalog", "fresh", chat_id=sid, kind="tool")[0]["lease"]
        assert new_lease["generation"] != lease["generation"]
        invoke(reject=True, lease=new_lease, **grant)
        checked = approval(invoke(lease=new_lease, preview=True))
        assert invoke(lease=new_lease, **checked) == original
        assert command(ws, "status", "reconnected", chat_id=sid)["mcp"][0]["status"] == "connected"
        invoke(reject=True, **grant)
        # A lost receipt must not turn the same spent authorization into a second call.
        db = tmp_path / "data/extensions/extensions.sqlite3"
        with closing(sqlite3.connect(db)) as conn, conn:
            assert conn.execute("DELETE FROM mcp_request_v2 WHERE request_id='attempt'").rowcount == 1
        invoke(reject=True, lease=new_lease, **checked)
        stale = approval(server("preview", spec=spec))
        with host.ws() as second:
            assert native_session(second) == sid
            assert command(second, "mcp.server", "remove", chat_id=sid, server_id="demo",
                           action="remove")["removed"]
        server("connect", spec=spec, reject=True, **stale)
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
        preview = server("preview", spec=spec)
        digest = preview["spec_digest"]
        reviewed = {"spec": spec, **approval(preview)}
        values = {"private-ref": one}
        server("preview", spec=spec, credential_values=values, reject=True)
        for invalid in ({"unknown": one}, {"private-ref": one, "other": two}, {"private-ref": ""}):
            server("connect", credential_values=invalid, reject=True, **reviewed)
            reviewed = {"spec": spec, **approval(server("preview", spec=spec))}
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
        server("connect", credential_values={"private-ref": two}, reject=True, **reviewed)
        reviewed = {"spec": spec, **approval(server("preview", spec=spec))}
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

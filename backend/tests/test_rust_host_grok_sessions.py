"""Grok metadata stays private to a reviewed, current main chat."""

import json
import os
from pathlib import Path

import pytest

from tests.test_rust_host import BINARY, frame
from tests.test_rust_host_grok_setup import grok, opened, status
from tests.test_rust_host_peer_updates import request
from tests.test_rust_host_windows import moved, open_window, pinned

pytestmark = pytest.mark.skipif(not BINARY or os.name != "posix", reason="requires the Rust host and Unix fixture")

HELPER = r'''
import json, os, pathlib, socket, sys, time
home = pathlib.Path(os.environ["GROK_HOME"])
assert os.environ['HOME'] == str(home)
assert not any(key.startswith("VARIANT1_") or key == "FIXTURE_PRIVATE" for key in os.environ)
args = sys.argv[1:]
mode = (home / "mode").read_text() if (home / "mode").exists() else ""
log = home / "operations"
def record(kind, value):
    with log.open('a') as f:
        print(json.dumps([kind, value, os.getpid()]), file=f)
if args[0] == '--leader':
    assert args[1] == '--leader-socket' and args[3] == '--resume'
    assert args[5:] == ['--cwd',str(pathlib.Path.cwd())]
    terminal = socket.socket(socket.AF_UNIX)
    terminal.connect(args[2])
    assert os.environ['TERM'] == 'xterm-256color'
    record("terminal", args[4])
    time.sleep(60)
    sys.exit(4)
if args[:2] == ['agent', 'leader']:
    assert args[2] == '--leader-socket'
    assert args[4:] == ['--relay-on-demand', '--no-auto-update', '--no-exit-on-disconnect']
    record("leader", args[3])
    sock = socket.socket(socket.AF_UNIX)
    sock.bind(args[3])
    sock.listen()
    time.sleep(60)
    sys.exit(4)
assert args[:3] == ['agent','--leader','--leader-socket'] and args[4:] == ['stdio']
sock = socket.socket(socket.AF_UNIX)
sock.connect(args[3])
record("agent", str(pathlib.Path.cwd()))
for line in sys.stdin:
    command = json.loads(line)
    assert command['jsonrpc'] == '2.0'
    method, params = command['method'], command['params']
    record(method, params)
    if method == 'initialize':
        assert params['protocolVersion'] == 1 and params['clientCapabilities'] == {}
        result = {'protocolVersion': 1, 'agentCapabilities': {'sessionCapabilities': {'resume': {}}}}
    elif method == 'session/list':
        if mode == 'denied':
            print(json.dumps({'jsonrpc':'2.0','id':command['id'],'error':{'code':-1,'message':'private-error'}}),flush=True)
            break
        if mode == 'permission':
            print(json.dumps({'jsonrpc':'2.0','id':1,'method':'session/request_permission','params':{}}),flush=True)
            time.sleep(60)
        if mode == 'huge':
            print('z' * 1500000,flush=True)
            break
        if params:
            assert params == {'cursor':'opaque-upstream-token'}
            result = {'sessions':[{'sessionId':'second'}]}
            if mode == 'repeat':
                result['nextCursor'] = params['cursor']
        else:
            row = {'sessionId':'native-1', 'title':'Saved Ω','cwd':str(pathlib.Path.cwd()),
                   'updatedAt':'2026-01-01T15:30:00Z', 'body':'private-body'}
            if mode == 'control':
                row['title'] = 'Private\u202e.txt'
            if mode == 'id':
                row['sessionId'] = '../arbitrary'
            if mode == 'dash':
                row['sessionId'] = '-option'
            if mode == 'changed':
                row['title'] = 'Changed after review'
            if mode == 'other':
                row['cwd'] = str(home)
            result = {'sessions':[row, row] if mode == 'duplicate' else [row], 'nextCursor':'opaque-upstream-token'}
    elif method in ('session/new', 'session/resume'):
        expected = {'cwd':str(pathlib.Path.cwd()), 'mcpServers':[]}
        if method == 'session/resume':
            expected['sessionId'] = 'native-1'
        assert params == expected
        if mode == 'drop':
            break
        result = {'sessionId':'wrong' if mode == 'mismatch' else expected.get('sessionId','created-1')}
    else:
        raise AssertionError(method)
    print(json.dumps({'jsonrpc':'2.0','id':command['id'],'result':result}),flush=True)
'''

@pytest.fixture
def listing(grok):
    (grok.base / 'cli.py').write_text(HELPER)
    return grok


def calls(g):
    p = g.home / 'operations'
    return [json.loads(line) for line in p.read_text().splitlines()] if p.exists() else []


def read(ws, chat, rid="read", **extra):
    return request(ws, "grok:sessions", chat, rid, review=True, **extra)[0]


def approve(ws, chat, row, rid="ok", **extra):
    data = dict(review_id=row["review_id"], expected_profile_id=row["profile_id"], confirmed=True)
    return request(ws, "grok:sessions", chat, rid, **{**data, **extra})[0]


def stopped(g):
    for name, value, pid in calls(g):
        if name == "leader":
            assert not Path(value).exists()
        with pytest.raises(ProcessLookupError):
            os.kill(pid, 0)


def test_only_fresh_confirmation_starts_private_controller_per_page(listing):
    g = listing
    with opened(g) as (host, ws, chat):
        state = status(ws, chat)
        assert state.get("guarded_sessions") is True
        assert not request(ws, "grok:sessions", chat, "legacy")[0]["ok"]
        assert not read(ws, chat, cursor="opaque-upstream-token")["ok"]
        initial = read(ws, chat)
        assert initial["ok"], initial
        row = initial["result"]["review"]
        assert row["profile_id"] == state["profile_id"] and row["home"] == str(g.home)
        assert row["executable"] == str(g.cli)
        assert row["schema"] == "variant1.grok-sessions.v1" and row["expires_in_ms"] == 60_000
        assert not calls(g)
        first = approve(ws, chat, row)
        assert first["ok"], first
        assert "private-body" not in str(first) and "opaque-upstream-token" not in str(first)
        result = first["result"]
        assert result["items"] == [{"session_id":"native-1","title":"Saved Ω","cwd":row["cwd"],
                                    "updated_at":"2026-01-01T15:30:00Z"}]
        assert result["viewer_chat_id"] == chat and result["profile_id"] == row["profile_id"]
        assert [item[0] for item in calls(g)] == ["leader", "agent", "initialize", "session/list"]
        stopped(g)
        assert not approve(ws, chat, row)["ok"]
        cursor = result["cursor"]
        with host.ws() as other:
            assert not read(other, chat, cursor=cursor)["ok"]
        next_review = read(ws, chat, "page-two", cursor=cursor)["result"]["review"]
        assert len(calls(g)) == 4
        nxt = approve(ws, chat, next_review, "load-two")["result"]
        assert nxt["cursor"] is None and nxt["items"] == [{"session_id":"second","title":"second",
                                                           "cwd":"","updated_at":""}]
        assert not read(ws, chat, "old", cursor=cursor)["ok"]
        assert len(calls(g)) == 8 and not g.source.exists()
        stopped(g)


@pytest.mark.parametrize("change", ["transfer", "executable", "profile", "approval", "owner", "new", "extra", "project"])
def test_stale_or_ambiguous_grants_never_spawn(listing, change):
    g = listing
    with opened(g) as (host, ws, chat):
        row = read(ws, chat)["result"]["review"]
        if change == "owner":
            with host.ws() as other:
                assert not approve(other, chat, row)["ok"]
        else:
            if change == "transfer":
                with host.ws(pinned(chat, view_handoff=1)) as window:
                    key = open_window(window, chat)
                    moved(ws, window, chat, key)
                    moved(window, ws, chat, key, "return", "back")
            if change == "executable":
                g.cli.write_text(g.cli.read_text() + "\n")
            if change == "profile":
                row["profile_id"] = "a" * 32
            if change == "project":
                root = g.base / "project Ω"
                root.mkdir()
                ws.send(json.dumps({"type":"chat:project:set","chat_id":chat,"request_id":"move","root":str(root)}))
                frame(ws, "chat:project:result", ok=True, request_id="move")
            if change == "new":
                read(ws, chat, "supersede")
            extra = {"cursor": "override"} if change == "extra" else {}
            assert not approve(ws, chat, row, confirmed=change != "approval", **extra)["ok"]
            assert not approve(ws, chat, row)["ok"]
        assert not calls(g)


@pytest.mark.parametrize("trial", [True, False])
def test_inventory_needs_the_opted_in_source_runtime(listing, trial):
    if not trial:
        listing.options.pop("VARIANT1_RUST_GROK_HOME")
    with opened(listing, mode="native-trial" if trial else "native") as (_, ws, chat):
        assert status(ws, chat).get("guarded_sessions") is not True
        assert not read(ws, chat)["ok"]
        assert not calls(listing)


@pytest.mark.parametrize("mode", ["repeat", "denied", "duplicate", "control", "id", "permission", "huge"])
def test_malformed_pages_and_acp_requests_end_both_processes(listing, mode):
    g = listing
    (g.home / "mode").write_text(mode)
    with opened(g) as (_, ws, chat):
        row = read(ws, chat)["result"]["review"]
        result = approve(ws, chat, row)
        if mode == "repeat":
            row = read(ws, chat, "again", cursor=result["result"]["cursor"])["result"]["review"]
            result = approve(ws, chat, row, "page-next")
        assert not result["ok"] and "private" not in str(result)
        assert all(item[0] in {"leader", "agent", "initialize", "session/list"} for item in calls(g))
        stopped(g)

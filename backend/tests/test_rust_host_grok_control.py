"""Control an existing synthetic leader without installing, starting, or messaging Grok."""

import json
import os
from pathlib import Path
import select
import shutil
import socket
import subprocess
import sys
import tempfile
import time

import pytest

from tests.test_rust_host import BINARY, native_session
from tests.test_rust_host_grok_setup import grok, opened, status
from tests.test_rust_host_peer_updates import new_chat, request
from tests.test_rust_host_windows import moved, open_window, pinned

pytestmark = pytest.mark.skipif(
    not BINARY or os.name != "posix" or not shutil.which("rustc"), reason="requires native host and Unix process fixture",
)

LEADER = r'''
use std::{env, os::unix::{net::UnixListener, process::CommandExt}, process::Command};

fn main() {
    let args: Vec<_> = env::args().collect();
    assert_eq!(args[1], "agent");
    if args[2] == "leader" {
        let _socket = UnixListener::bind(&args[4]).unwrap();
        let status = Command::new(env::var("HOST").unwrap())
            .args(["--peer-bridge","--harness","grok","--profile-id",&env::var("PROFILE").unwrap(),
                   "--discovery-dir",&env::var("REGISTRY").unwrap()])
            .status().unwrap();
        assert!(status.success());
    } else {
        assert_eq!(args[2], "--leader");
        assert_eq!(args[3], "--leader-socket");
        assert_eq!(args[5], "stdio");
        panic!("{}", Command::new(env!("CONTROL_PYTHON")).args(["-IB", "agent.py", &args[4]]).exec());
    }
}
'''

AGENT = r'''
import json, os, sys
from pathlib import Path
home = Path(os.environ["GROK_HOME"])
assert "FIXTURE_PRIVATE" not in os.environ
assert sys.argv[1] == (home / "endpoint").read_text()
mode = (home / "mode").read_text() if (home / "mode").exists() else ""
session = "native-1"
cwd = str(Path.cwd())

def record(method):
    with (home / "calls").open("a") as log:
        print(json.dumps([os.getpid(), method]), file=log)

def emit(**msg):
    print(json.dumps({"jsonrpc":"2.0", **msg}), flush=True)

for line in sys.stdin:
    call = json.loads(line)
    method = call["method"]
    record(method)
    if method == "initialize":
        result = {"protocolVersion":1, "agentCapabilities":{"sessionCapabilities":{"resume":{}}}}
    elif method == "_x.ai/sessions/list":
        if mode == "interrupted":
            Path(sys.argv[1]).unlink()
        item = {"sessionId":session,"cwd":str(home) if mode == "cwd" else cwd,"resident":mode != "gone"}
        result = {"result":{"sessions":[item, item] if mode == "duplicate" else [item]}}
    elif method == "session/resume":
        assert call["params"] == {"sessionId":session, "mcpServers":[], "cwd":cwd}
        result = {"sessionId":"another" if mode == "wrong" else session}
    else:
        raise SystemExit(29)
    emit(id=call["id"], result=result)
    if method == "session/resume" and mode.startswith("permission"):
        call = {"toolCallId":"action_6","title":"Inspect private folder Ω",
                "kind":"read","rawInput":{"scope":"folder","name":"file"}}
        options = [{"optionId":"remember","kind":"allow_always","name":"Always"},
                   {"optionId":"once","kind":"allow_once","name":"Allow this time"},
                   {"optionId":"no","kind":"reject_once","name":"Refuse"}]
        params = {"sessionId":session, "toolCall":call, "options":options}
        if mode == "permission-cross":
            params["sessionId"] = "some-other-session"
        elif mode == "permission-persistent":
            params["options"] = options[:1]
        elif mode == "permission-duplicate":
            options[0]["optionId"] = "once"
        elif mode == "permission-kind":
            options[0]["kind"] = "allow_once"
        elif mode == "permission-big":
            call["rawInput"]["padding"] = "y" * 4096
        elif mode == "permission-bidi":
            call["title"] += "\u202e"
        elif mode == "permission-replay":
            params["_meta"] = {"isReplay": True}
        def ask():
            msg = {"method":"session/request_permission", "id":"rpc.1", "params":params}
            if mode == "permission-keys":
                text = json.dumps({"jsonrpc":"2.0", **msg}).replace('"scope":', '"scope":"another", "scope":')
                print(text, flush=True)
            else:
                emit(**msg)
        ask()
        if mode == "permission-overlap":
            ask()
        line = sys.stdin.readline()
        if not line:
            break
        answer = json.loads(line)
        record(answer)
        if mode == "permission-reused":
            ask()
'''


@pytest.fixture(scope="module")
def shim(tmp_path_factory):
    path = tmp_path_factory.mktemp("grok-controller") / "grok"
    subprocess.run(["rustc", "--edition=2021", "-o", path, "-"], input=LEADER, timeout=60,
                   text=True, check=True, env={**os.environ, "CONTROL_PYTHON": sys.executable})
    return path


@pytest.fixture
def controlled(grok, shim):
    grok.cli = grok.base / "grok"
    shutil.copy2(shim, grok.cli)
    grok.options["VARIANT1_RUST_GROK_EXECUTABLE"] = str(grok.cli)
    root = grok.base / "profile"
    root.mkdir()
    (root / "agent.py").write_text(AGENT)
    with opened(grok) as (host, ws, chat), tempfile.TemporaryDirectory(prefix="v1-") as folder:
        endpoint = Path(folder).resolve() / "socket"
        (grok.home / "endpoint").write_text(str(endpoint))
        state = status(ws, chat)
        assert state["published"] and state["guarded_connect"] and not state["items"]
        env = {"GROK_SESSION_ID":"native-1", "GROK_HOME":str(grok.home), "HOST":str(BINARY),
               "PROFILE":state["profile_id"], "REGISTRY":str(grok.registry), "HOME":str(root)}
        with subprocess.Popen([grok.cli, "agent", "leader", "--leader-socket", endpoint],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, cwd=root, env=env) as leader:
            try:
                rpc = {"jsonrpc":"2.0", "id":1, "method":"tools/call",
                       "params":{"name":"peers_connection", "arguments":{}}}
                leader.stdin.write(json.dumps(rpc).encode() + b"\n")
                leader.stdin.flush()
                assert select.select([leader.stdout], [], [], 12)[0]
                reply = json.loads(leader.stdout.readline())
                item = json.loads(reply["result"]["content"][0]["text"])
                assert item["peer_id"] == "grok:native-1", item
                grok.leader, grok.endpoint, grok.host = leader, endpoint, host
                yield grok, ws, chat
            finally:
                leader.stdin.close()
                leader.wait(timeout=8)


def invoke(ws, chat, rid, **fields):
    return request(ws, "grok:connect", chat, rid, **fields)[0]


def plan(ws, chat, **override):
    data = status(ws, chat)
    row, = data["items"]
    assert row["status"] == "connected" and row["controller_connected"] is False
    fields = dict(review=True, binding_id="session_native-1", expected_profile_id=data["profile_id"],
                  expected_connection_epoch=row["connection_epoch"], expected_review_id=row["review_id"])
    return invoke(ws, chat, "plan", **{**fields, **override})


def review(ws, chat):
    reply = plan(ws, chat)
    assert reply["ok"], reply
    return reply["result"]["review"]


def attach(ws, chat, row, rid="confirm"):
    return invoke(ws, chat, rid, confirmed=True, expected_profile_id=row["profile_id"], review_id=row["review_id"])


def calls(g):
    return [json.loads(line) for line in g.calls.read_text().splitlines()] if g.calls.exists() else []


def methods(g):
    return [name for pid, name in calls(g)]


def ended(g):
    deadline = time.monotonic() + 4
    assert calls(g)
    for pid in {pid for pid, name in calls(g)}:
        while True:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                break
            assert time.monotonic() < deadline, "controller still running"
            time.sleep(.02)


def test_operator_connection_and_disconnect_are_private_and_do_not_stop_the_leader(controlled):
    g, ws, chat = controlled
    row = review(ws, chat)
    assert row["schema"] == "variant1.grok-connect.v1" and row["leader_pid"] == g.leader.pid
    assert row["cwd"] == str(g.base / "profile") and row["session_id"] == "native-1"
    assert not calls(g)
    result = attach(ws, chat, row)
    assert result["ok"] and result["result"]["connected"], result
    assert not attach(ws, chat, row, "duplicate")["ok"]
    current, = status(ws, chat)["items"]
    assert current["controller_connected"] and len(current["controller_id"]) == 48
    with g.host.ws() as other:
        assert native_session(other) == chat
        second = review(other, chat)
        assert not attach(other, chat, second)["ok"]
    proof = dict(binding_id=row["binding_id"], disconnect=True, expected_profile_id=row["profile_id"],
                 expected_connection_epoch=row["connection_epoch"])
    assert not invoke(ws, chat, "old", **proof, expected_controller_id="f"*48)["ok"]
    result = invoke(ws, chat, "stop", **proof, expected_controller_id=current["controller_id"])
    assert result["ok"] and not result["result"]["connected"], result
    ended(g)
    assert g.leader.poll() is None
    assert not status(ws, chat)["items"][0]["controller_connected"]
    assert methods(g) == ["initialize", "_x.ai/sessions/list", "session/resume"]


@pytest.mark.parametrize("change", ["epoch", "proof", "socket", "socket_permissions", "cli", "transfer"])
def test_leader_checks_are_repeated_before_launch(controlled, change):
    g, ws, chat = controlled
    row = review(ws, chat)
    if change == "epoch":
        assert not plan(ws, chat, expected_connection_epoch=row["connection_epoch"] + 1)["ok"]
    elif change == "proof":
        assert not plan(ws, chat, expected_review_id="0" * 64)["ok"]
    elif change == "socket":
        g.endpoint.rename(g.endpoint.with_name("previous"))
        with socket.socket(socket.AF_UNIX) as replacement:
            replacement.bind(str(g.endpoint))
    elif change == "socket_permissions":
        g.endpoint.parent.chmod(0o777)
    elif change == "cli":
        g.cli.rename(g.cli.with_suffix(".old"))
        g.cli.write_bytes(b"#!/bin/sh\nexit 1\n")
        g.cli.chmod(0o700)
    elif change == "transfer":
        with g.host.ws(pinned(chat, view_handoff=1)) as other:
            token = open_window(other, chat)
            moved(ws, other, chat, token)
            assert not attach(other, chat, row)["ok"]
            moved(other, ws, chat, token, "return", "back")
    assert not attach(ws, chat, row)["ok"]
    assert not calls(g)


@pytest.mark.parametrize("mode", ["gone", "duplicate", "cwd", "wrong", "interrupted"])
def test_attached_client_checks_the_live_roster_and_resume_receipt(controlled, mode):
    g, ws, chat = controlled
    (g.home / "mode").write_text(mode)
    row = review(ws, chat)
    result = attach(ws, chat, row)
    assert not result["ok"] and result["error"]["commit_state"] == "unknown", result
    assert not attach(ws, chat, row, "repeat")["ok"]
    assert not status(ws, chat)["items"][0]["controller_connected"]
    ended(g)
    expected = ["initialize", "_x.ai/sessions/list"]
    assert methods(g) == expected + (["session/resume"] if mode == "wrong" else [])
    assert g.leader.poll() is None


@pytest.mark.parametrize("event", ["socket", "view", "drop"])
def test_controller_exits_on_loss_of_binding(controlled, event):
    g, ws, chat = controlled
    assert attach(ws, chat, review(ws, chat))["ok"]
    if event == "socket":
        g.endpoint.unlink()
    elif event == "drop":
        ws.close()
    else:
        assert new_chat(ws, "leave") != chat
    ended(g)
    assert g.leader.poll() is None
    assert methods(g) == ["initialize", "_x.ai/sessions/list", "session/resume"]

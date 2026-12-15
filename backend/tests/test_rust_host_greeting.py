"""Check that each desktop connection identifies the instance selected at startup."""

import json

import httpx
import pytest
from websockets.sync.client import connect

from tests.test_rust_host import BINARY, frame, running
from tests.test_rust_host_profile_owner import direct
from tests.test_rust_host_windows import pinned

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def greeting(ws, record, *, native=False, trial=False, detached=None):
    hello = json.loads(ws.recv(timeout=8))
    assert hello["type"] == "hello" and hello["ready"] is True
    assert record["token"] not in json.dumps(hello)
    assert hello["version"] == record["version"]
    if native:
        assert hello["host_runtime"] == "rust" and hello["service_runtime"] == "native"
        assert hello["trial_profile"] is trial
        assert hello["view_role"] == ("main" if detached is None else "detached_chat")
        assert hello["view_handoff"] is (detached is not None)
        assert isinstance(hello["view_chat_id"], str) and hello["view_chat_id"].strip()
        if detached is not None:
            assert hello["view_chat_id"] == detached
    else:
        assert not {"host_runtime", "service_runtime", "trial_profile", "view_role",
                    "view_handoff", "view_chat_id"}.intersection(hello)
    assert hello["instance_id"] == record["instance_id"]
    return hello.get("submission_origin")


def test_direct_python_reconnects_to_same_instance(tmp_path):
    with direct(tmp_path):
        record = json.loads((tmp_path / "python.json").read_bytes())
        port = record["port"]
        with httpx.Client(trust_env=False, timeout=4) as client:
            health = client.get(f"http://127.0.0.1:{port}/health").json()
            assert health["instance_id"] == record["instance_id"]
        for _ in range(2):
            with connect(f"ws://127.0.0.1:{port}/ws?token={record['token']}",
                         open_timeout=5, close_timeout=1, max_size=16 * 1024 * 1024) as ws:
                greeting(ws, record)


def test_python_adapter_retains_its_launcher_identity(tmp_path):
    with running(tmp_path, mode="adapter") as host:
        for _ in range(2):
            with host.ws() as ws:
                greeting(ws, host.info)


@pytest.mark.parametrize("mode", ["native", "native-trial"])
def test_native_hello_tracks_reconnect_detach_and_restart(tmp_path, mode):
    instances = set()
    trial = mode == "native-trial"
    for _ in range(2):
        with running(tmp_path, mode=mode) as host:
            assert host.info["instance_id"] not in instances
            instances.add(host.info["instance_id"])
            with host.ws() as ws:
                owner = greeting(ws, host.info, native=True, trial=trial)
                ws.send('{"type":"chat:sessions"}')
                sid = frame(ws, "chat:sessions")["active_id"]
                with host.ws(pinned(sid, view_handoff=1)) as child:
                    other = greeting(child, host.info, native=True, trial=trial, detached=sid)
            with host.ws() as ws:
                again = greeting(ws, host.info, native=True, trial=trial)
            assert owner and other and again and len({owner, other, again}) == 3
            host.shutdown()

"""Check that each desktop connection identifies the instance selected at startup."""

import json

import pytest

from tests.host.test_host import BINARY, frame, running
from tests.host.test_windows import pinned

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def greeting(ws, record, *, trial=False, detached=None):
    hello = json.loads(ws.recv(timeout=8))
    assert hello["type"] == "hello" and hello["ready"] is True
    assert record["token"] not in json.dumps(hello)
    assert hello["version"] == record["version"]
    assert hello["host_runtime"] == "rust" and hello["service_runtime"] == "native"
    assert hello["trial_profile"] is trial
    if trial or detached is not None:
        assert "project_search_version" not in hello
    else:
        assert hello["project_search_version"] == 1
    assert hello["view_role"] == ("main" if detached is None else "detached_chat")
    assert hello["view_handoff"] is (detached is not None)
    assert isinstance(hello["view_chat_id"], str) and hello["view_chat_id"].strip()
    if detached is not None:
        assert hello["view_chat_id"] == detached
    assert hello["instance_id"] == record["instance_id"]
    return hello.get("submission_origin")


@pytest.mark.parametrize("mode", [None, "native", "native-trial"])
def test_native_hello_tracks_reconnect_detach_and_restart(tmp_path, mode):
    instances = set()
    trial = mode == "native-trial"
    for _ in range(2):
        with running(tmp_path, mode=mode) as host:
            assert host.info["instance_id"] not in instances
            instances.add(host.info["instance_id"])
            with host.ws() as ws:
                owner = greeting(ws, host.info, trial=trial)
                ws.send('{"type":"chat:sessions"}')
                sid = frame(ws, "chat:sessions")["active_id"]
                with host.ws(pinned(sid, view_handoff=1)) as child:
                    other = greeting(child, host.info, trial=trial, detached=sid)
            with host.ws() as ws:
                again = greeting(ws, host.info, trial=trial)
            assert owner and other and again and len({owner, other, again}) == 3
            host.shutdown()

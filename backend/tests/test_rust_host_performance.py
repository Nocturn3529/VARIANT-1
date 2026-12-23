"""Exercise manual system and local inference summaries on disposable profiles."""

import json

import psutil
import pytest

from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_http import CHAT, PROMPT
from tests.test_rust_host_local import assert_gone, configure, simulator
from tests.test_rust_host_usage import query

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
KIND = "performance:summary"
EMPTY = {
    "window_s": 300, "limit": 512, "active": 0, "completed": 0, "failed": 0,
    "cancelled": 0, "output_tokens": 0, "avg_decode_tps": None, "avg_first_token_ms": None,
}


def summary(ws, sid, request):
    reply = query(ws, KIND, session_id=sid, request_id=request)
    result = reply.pop("result")
    assert reply == {"type": KIND, "session_id": sid, "request_id": request, "ok": True}
    assert set(result) == {"schema", "system", "local"}
    assert result["schema"] == "variant1.performance-summary.v1"
    system = result["system"]
    assert set(system) == {"logical_cpus", "cpu_percent", "total_bytes", "available_bytes"}
    assert system["logical_cpus"] is None or system["logical_cpus"] > 0
    assert system["cpu_percent"] is None or (
        system["logical_cpus"] and 0 <= system["cpu_percent"] <= 100)
    assert system["total_bytes"] is None or system["total_bytes"] > 0
    assert system["available_bytes"] is None or 0 <= system["available_bytes"] <= system["total_bytes"]
    local = result["local"]
    assert set(local) == set(EMPTY)
    assert local["limit"] == 512 and local["window_s"] == 300
    return local


@pytest.mark.parametrize("mode", ["native", "native-trial"])
def test_main_view_only_and_no_automatic_service_or_subscription(tmp_path, mode):
    with running(tmp_path, mode=mode) as host, host.ws() as ws:
        assert frame(ws, "hello")["performance_summary"] is True
        ws.send('{"type":"chat:sessions"}')
        sid = frame(ws, "chat:sessions")["active_id"]
        ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
        frame(ws, "chat:session")
        for request in ["one", "two"]:
            assert summary(ws, sid, request) == EMPTY
        for invalid in [
            {}, {"session_id": sid}, {"request_id": "missing-chat"},
            {"request_id": "wrong", "session_id": "other"},
            {"request_id": "extra", "session_id": sid, "model": "should-not-echo"},
            {"request_id": "not valid", "session_id": sid},
            {"request_id": "a" * 129, "session_id": sid},
        ]:
            reply = query(ws, KIND, **invalid)
            assert reply["ok"] is False and "result" not in reply
            assert "should-not-echo" not in json.dumps(reply)
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as other:
            assert frame(other, "hello")["performance_summary"] is False
            reply = query(other, KIND, session_id=sid, request_id="denied")
            assert reply["ok"] is False and "result" not in reply
        assert not psutil.Process(host.proc.pid).children()


def test_aggregate_counts_without_request_or_model_identity(tmp_path, simulator):
    root, _, _ = configure(tmp_path, simulator)
    (root / "gateway.case").write_text("hold")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        assert summary(ws, sid, "cold") == EMPTY
        assert not (root / "starts").exists()
        with host.http.stream("POST", f"http://{host.base}{CHAT}", headers=host.auth, timeout=20,
                              json={"stream": True, "messages": PROMPT}) as response:
            lines = response.iter_lines()
            assert "東京" in next(lines)
            assert summary(ws, sid, "live") == {**EMPTY, "active": 1}
            (root / "resume").touch()
            assert "data: [DONE]" in list(lines)
        done = summary(ws, sid, "finished")
        assert done["completed"] == 1 and not done["active"]
        assert done["output_tokens"] == 2 and not done["failed"] and not done["cancelled"]
        assert done["avg_first_token_ms"] > 0
        assert "first.gguf" not in json.dumps(done)
        ws.send('{"type":"ping"}')
        assert json.loads(ws.recv(timeout=5))["type"] == "pong"
    assert_gone(root)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        assert summary(ws, sid, "reopened") == EMPTY

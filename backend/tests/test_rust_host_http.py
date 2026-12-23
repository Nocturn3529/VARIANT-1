"""Authenticated local inference over disposable native HTTP and a private model simulator."""

import json
import time
from concurrent.futures import ThreadPoolExecutor

import httpx
import pytest

from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_local import assert_gone, configure, simulator


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
CHAT = "/v1/chat/completions"
PROMPT = [{"role": "user", "content": "private model prompt"}]


def request(host, path, body=None):
    method = "GET" if body is None else "POST"
    return host.call(method, path, headers={**host.auth, "Cookie": "secret=fixture"}, json=body, timeout=25)


def test_local_gateway_status_is_passive_and_inference_is_authenticated(tmp_path, simulator):
    root, _, _ = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host:
        for path in ("/status", "/v1/status", "/v1/models", "/recipes", "/runtime/targets", "/gpus"):
            assert host.call("GET", path).status_code == 401
        for path in (CHAT, "/tokenize", "/v1/tokenize", "/evict", "/launch/sample"):
            assert host.call("POST", path).status_code == 401
        assert host.call("GET", "/status", headers=[*host.auth.items(), *host.auth.items()]).status_code == 401
        assert request(host, "/status").json() == request(host, "/v1/status").json()
        status = request(host, "/status").json()
        assert not status["ready"] and status["model"] == "first.gguf"
        assert request(host, "/recipes").json()["items"] == []
        assert request(host, "/runtime/targets").json()["items"][0]["runtime_id"] == "llamacpp"
        assert request(host, "/gpus").json() == []
        assert request(host, CHAT, ["invalid"]).status_code == 400
        assert host.call("POST", "/tokenize", content=b"{", headers=host.auth).status_code == 400
        for model in ("second.gguf", "https://invalid.example/", {"name": "default"}):
            reply = request(host, CHAT, {"model": model, "messages": PROMPT})
            assert reply.status_code == 400 and reply.json()["error"]["code"] == "model_not_attached"
        assert not (root / "starts").exists()
        entry, = request(host, "/v1/models").json()["data"]
        assert entry["id"] == "first.gguf" and entry["owned_by"] == "variant1"
        assert request(host, "/v1/status").json()["ready"]
        for path, key in (("/tokenize", "content"), ("/v1/tokenize", "text")):
            assert request(host, path, {key: "東京!"}).json() == {"count": 3}
            assert json.loads((root / "tokens.request").read_bytes()) == {"content": "東京!"}
        assert not (root / "unexpected-headers").exists()
        assert request(host, "/evict", {}).json() == {"ok": True}
        assert not request(host, "/status").json()["ready"]
        assert_gone(root)


def test_gateway_shares_local_selection_and_preserves_only_metrics(tmp_path, simulator):
    root, _, _ = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        ws.send('{"type":"inference:platform:get"}')
        assert frame(ws, "inference:platform")["gateway"]["enabled"]
        (root / "gateway.case").write_text("reply")
        for model in ("default", "variant1-local", "first.gguf", ""):
            response = request(host, CHAT, {"model": model, "messages": PROMPT})
            assert response.json()["choices"][0]["message"]["content"] == "private reply"
        (root / "gateway.case").write_text("stream")
        response = request(host, CHAT, {"stream": True, "messages": PROMPT})
        assert response.status_code == 200 and response.headers["content-type"] == "text/event-stream"
        assert "東京" in response.text and response.text.endswith("data: [DONE]\n\n")
        assert len((root / "starts").read_text().splitlines()) == 1
        model_input, = root.glob("*.request")
        assert json.loads(model_input.read_bytes()) == {"model": "first.gguf", "messages": PROMPT, "stream": True}
        assert not (root / "unexpected-headers").exists()
        ws.send('{"type":"inference:operations"}')
        page = frame(ws, "inference:operations")
        assert page["windows"]["5m"]["requests"] == 5
        assert page["windows"]["5m"]["prompt_tokens"] == 23
        assert page["windows"]["5m"]["output_tokens"] == 14
        assert all(row["status"] == "complete" and row["source"] == "gateway" for row in page["recent_requests"])
        assert "private" not in (tmp_path / "data/inference/request_history.json").read_text()
        host.shutdown()
    assert_gone(root)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        ws.send('{"type":"inference:operations"}')
        assert frame(ws, "inference:operations")["recent_requests"] == page["recent_requests"]
        assert len((root / "gateway.calls").read_text().splitlines()) == 5


def test_gateway_no_redispatch_on_lost_reply_redirect_or_broken_stream(tmp_path, simulator):
    root, _, _ = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host:
        for case, code in (("lost", 502), ("redirect", 307), ("error", 503)):
            (root / "gateway.case").write_text(case)
            response = request(host, CHAT, {"messages": PROMPT, "stream": case == "error"})
            assert response.status_code == code and "location" not in response.headers
        (root / "gateway.case").write_text("truncated")
        with pytest.raises(httpx.RemoteProtocolError):
            request(host, CHAT, {"stream": True, "messages": PROMPT})
        assert (root / "gateway.calls").read_text().splitlines() == ["lost", "redirect", "error", "truncated"]
        log = (tmp_path / "data/inference/request_history.json").read_text()
        assert [row["status"] for row in json.loads(log)["items"]] == ["error"] * 4
        assert "private" not in log
        assert request(host, "/status").json()["ready"]
        host.shutdown()
    assert_gone(root)


@pytest.mark.parametrize("disconnect", [False, True])
def test_lease_held_until_stream_ends_or_client_disconnects(tmp_path, simulator, disconnect):
    root, _, _ = configure(tmp_path, simulator)
    (root / "gateway.case").write_text("hold")
    with running(tmp_path, mode="native") as host, ThreadPoolExecutor(max_workers=1) as pool:
        with host.http.stream("POST", f"http://{host.base}{CHAT}", headers=host.auth, timeout=25,
                              json={"stream": True, "messages": PROMPT}) as response:
            iterator = response.iter_lines()
            assert "東京" in next(iterator)
            pending = pool.submit(request, host, "/evict", {})
            time.sleep(.15)
            assert not pending.done()
            if not disconnect:
                (root / "resume").touch()
                assert "data: [DONE]" in list(iterator)
        assert pending.result(timeout=6).json() == {"ok": True}
        assert_gone(root)
        log = tmp_path / "data/inference/request_history.json"
        deadline = time.monotonic() + 4
        while time.monotonic() < deadline and not log.exists():
            time.sleep(.02)
        receipt, = json.loads(log.read_bytes())["items"]
        assert receipt["status"] == ("cancelled" if disconnect else "complete")
        assert (root / "gateway.calls").read_text().splitlines() == ["hold"]

"""Stream benchmarks stay private and publish only complete results."""

import json
import threading
import time
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest

from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_inference import PRIVATE, ask
from tests.test_rust_host_local import assert_gone, configure, simulator

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


@contextmanager
def endpoint(kind):
    requests = []
    started, release = threading.Event(), threading.Event()

    class Fixture(BaseHTTPRequestHandler):
        def do_POST(self):
            payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            requests.append((self.path, self.headers.get("Authorization"), payload))
            started.set()
            if kind == "hold":
                release.wait(15)
            if kind == "redirect":
                self.send_response(307)
                self.send_header("Location", "/unapproved")
                self.end_headers()
                return
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            events = [
                {"choices": [{"delta": {"content": "hidden-output"}}]},
                {"choices": [{"delta": {"content": "東京"}}]},
            ]
            if kind != "eof":
                events += [{"choices": [{"delta": {}, "finish_reason": "stop"}]},
                           {"choices": [], "usage": {"completion_tokens": 9}}]
            try:
                for event in events:
                    self.wfile.write(("data: " + json.dumps(event) + "\n\n").encode())
                    self.wfile.flush()
                    time.sleep(.005)
                if kind != "eof":
                    self.wfile.write(b"data: [DONE]\n\n")
            except OSError:
                pass

        def log_message(self, *_):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}", requests, started
        finally:
            release.set()
            server.shutdown()
            thread.join(5)


def start(ws, url, *, request="benchmark", rounds=2, expected="inference:benchmark:job"):
    body = {"type": "inference:benchmark:start", "request_id": request, "prompt": PRIVATE,
            "rounds": rounds}
    if url:
        body.update(endpoint=url, model="fixture")
    ws.send(json.dumps(body))
    return frame(ws, expected, request_id=request)


def wait(ws, job, status):
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        report = ask(ws, "inference:benchmarks")
        assert report["job"]["id"] == job["id"]
        assert "hidden-output" not in json.dumps(report)
        if report["job"]["status"] not in {"queued", "running"}:
            assert report["job"]["status"] == status, report["job"]
            return report
        time.sleep(.04)
    pytest.fail("benchmark did not settle")


def test_stream_and_replay_never_store_input_or_response(tmp_path):
    with endpoint("ok") as (url, seen, _), running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        with host.ws(f"&view_role=detached_chat&view_chat_id={chat}") as detached:
            frame(detached, "hello")
            assert start(detached, url, expected="error")["error"] == "main_deck_required"
        start(ws, url + "?key=anything", expected="error")
        assert not seen
        job = start(ws, url + "/v1")
        report = wait(ws, job, "done")
        row, = report["items"]
        assert row["output_tokens"] == 18 and row["rounds"] == len(row["samples"]) == 2
        assert row["decode_tps_avg"] > 0 and 0 < row["ttft_ms_avg"] <= row["latency_ms_avg"]
        assert report["recommendations"][0]["model"] == "fixture"
        assert ask(ws, "inference:operations")["benchmark_job"]["result_id"] == row["id"]
        assert ask(ws, "inference:platform:get", "inference:platform")["benchmarks"]["job"]["status"] == "done"
        assert start(ws, url + "/v1")["id"] == job["id"]
        start(ws, url, rounds=5, expected="error")
        assert len(seen) == 2
        assert all(path == "/v1/chat/completions" and auth is None and body["stream"]
                   and body["messages"][0]["content"] == PRIVATE for path, auth, body in seen)
        data = (tmp_path / "data/inference/benchmarks.json").read_text()
        assert PRIVATE not in data and "hidden-output" not in data
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        restored = ask(ws, "inference:benchmarks")
        assert restored["items"] == [row] and restored["job"] is None


@pytest.mark.parametrize("kind", ["redirect", "eof", "hold"])
def test_benchmark_failure_or_cancel_never_publishes(tmp_path, kind):
    with endpoint(kind) as (url, seen, started), running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        job = start(ws, url)
        assert started.wait(5)
        if kind == "hold":
            start(ws, url, request="second", expected="error")
            ask(ws, "inference:benchmark:cancel", "error", id="stale")
            result = ask(ws, "inference:benchmark:cancel", "inference:benchmark:cancelled", id=job["id"])
            assert result["cancelled"]
        report = wait(ws, job, "cancelled" if kind == "hold" else "failed")
        assert report["items"] == [] and len(seen) == 1
        assert not (tmp_path / "data/inference/benchmarks.json").exists()


def test_local_benchmark_uses_a_managed_model_lease(tmp_path, simulator):
    directory, models, _ = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        job = start(ws, "", rounds=1)
        report = wait(ws, job, "done")
        assert report["items"][0]["model"] == models["first"]
        assert len(list(directory.glob("*.request"))) == 1
    assert_gone(directory)

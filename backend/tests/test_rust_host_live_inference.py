"""Disposable llama-server traffic, lifecycle and model-only telemetry."""

import json
import time

import pytest

from observability.cloud_usage import CloudUsageTelemetry
from tests.test_rust_host import BINARY, finish, frame, native_session, running, submit
from tests.test_rust_host_http import CHAT, PROMPT, request
from tests.test_rust_host_local import assert_gone, configure, simulator
from tests.test_rust_host_usage import assert_projection, cloud_path, query


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def operations(ws):
    ws.send('{"type":"inference:operations","request_id":"inspect-live"}')
    return frame(ws, "inference:operations", request_id="inspect-live")


@pytest.mark.parametrize("interrupt", [True, False])
def test_active_gateway_reports_decode_and_exact_terminal_outcome(tmp_path, simulator, interrupt):
    root, _, _ = configure(tmp_path, simulator)
    (root / "gateway.case").write_text("hold")
    with running(tmp_path, mode="native") as host, host.ws() as watch:
        sid = native_session(watch)
        watch.send('{"type":"inference:telemetry"}')
        idle = frame(watch, "inference:telemetry")
        assert idle["state"] == "idle" and not idle["active_requests"]
        assert not (root / "starts").exists()
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
            assert native_session(detached) == sid
            detached.send('{"type":"inference:telemetry","request_id":"denied"}')
            assert frame(detached, "error", request_id="denied")["error"]
            with host.http.stream("POST", f"http://{host.base}{CHAT}", headers=host.auth, timeout=20,
                                  json={"stream": True, "messages": PROMPT}) as response:
                lines = response.iter_lines()
                assert "東京" in next(lines)
                live = frame(watch, "inference:telemetry", state="decode")
                assert live["source"] == "gateway" and live["model"] == "first.gguf"
                assert live["active_requests"] == 1 and live["output_tokens"] > 0
                assert live["ttft_ms"] > 0 and not live["runtime_endpoint"]
                assert "private" not in json.dumps(live) and "東京" not in str(live)
                current = operations(watch)["live"]
                assert current["request_id"] == live["request_id"] and current["status"] == "running"
                if not interrupt:
                    (root / "resume").touch()
                    assert "data: [DONE]" in list(lines)
            status = "cancelled" if interrupt else "complete"
            end = frame(watch, "inference:telemetry", status=status)
            assert end["active_requests"] == 0 and end["request_id"] == live["request_id"]
            assert end["rolling_cancelled"] == int(interrupt) and end["rolling_failed"] == 0
            assert end["rolling_completed"] == int(not interrupt)
            if not interrupt:
                assert end["prompt_tokens"] == 7 and end["rolling_output_tokens"] == 2
            detached.send('{"type":"inference:telemetry","request_id":"still-denied"}')
            while True:
                event = json.loads(detached.recv(timeout=3))
                assert event["type"] != "inference:telemetry"
                if event.get("request_id") == "still-denied":
                    break
        deadline = time.monotonic() + 3
        while not (rows := operations(watch)["recent_requests"]) and time.monotonic() < deadline:
            time.sleep(.02)
        receipt, = rows
        assert receipt["request_id"] == end["request_id"] and receipt["status"] == status
    assert_gone(root)


def test_gateway_and_local_chat_share_counts_then_restart_with_only_bounded_history(tmp_path, simulator):
    root, _, _ = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "local-turn", "sensitive message")
        assert finish(ws, sid, "local-turn") == "local reply"
        chat = operations(ws)
        assert chat["live"]["source"] == "chat" and chat["live"]["status"] == "complete"
        assert chat["live"]["model"] == "first.gguf"
        assert chat["live"]["rolling_completed"] == 1
        for case in ("reply", "lost"):
            (root / "gateway.case").write_text(case)
            result = request(host, CHAT, {"messages": PROMPT})
            assert result.is_success == (case == "reply")
        page = operations(ws)
        assert page["live"]["state"] == "error"
        assert page["live"]["rolling_completed"] == 2 and page["live"]["rolling_failed"] == 1
        assert page["windows"]["5m"]["requests"] == 3
        assert [row["source"] for row in page["recent_requests"]] == ["gateway", "gateway", "chat"]
        assert len({row["request_id"] for row in page["recent_requests"]}) == 3
        totals = query(ws, "model:usage")["model_usage"]["totals"]
        assert totals["local_requests"] == 1
        assert totals["completion_tokens"] == chat["live"]["output_tokens"] == 1
        assert query(ws)["items"][0]["usage"] is None
        log = (tmp_path / "data/inference/request_history.json").read_text()
        for item in ("sensitive", "private", "local reply", "127.0.0.1", str(tmp_path), sid):
            assert item not in log
    assert_gone(root)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        fresh = operations(ws)
        assert not fresh["live"]["active_requests"] and not fresh["live"]["rolling_completed"]
        assert fresh["recent_requests"] == page["recent_requests"]
        assert (root / "gateway.calls").read_text().splitlines() == ["reply", "lost"]


@pytest.mark.parametrize("case,prompt,output,cost", [
    ("timings", 10, 4, None),
    ("reported", 15, 5, 0.00015),
    ("limited", 12, 1, 0),
])
def test_daily_local_timings_match_python_without_changing_raw_usage(tmp_path, simulator,
                                                                    case, prompt, output, cost):
    root, _, _ = configure(tmp_path, simulator)
    (root / "gateway.case").write_text(case)
    path = cloud_path(tmp_path)
    CloudUsageTelemetry(str(path)).record(
        "local", "first.gguf", 3, 2, 5, inference_time_s=.4, runtime_id="llamacpp",
        prefill_tps=20, generation_tps=3, ttft_ms=50,
    )
    reference = tmp_path / "reference.json"
    reference.write_bytes(path.read_bytes())
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, case, "measure local")
        assert finish(ws, sid, case) == "measured"
        live = operations(ws)["live"]
        assert (live["prompt_tps"], live["decode_tps"]) == (40, 5)
        receipt, = query(ws)["items"]
        counts = receipt["usage"]
        assert counts["input_tokens"] == (None if case == "timings" else prompt)
        assert counts["output_tokens"] == (output if case == "reported" else None)
        assert counts["cached_input_tokens"] == 2 and counts.get("cost_usd") == cost
        assert "timings" not in counts and "prefill_tps" not in counts
        actual = query(ws, "model:usage", days=7)["model_usage"]
        model, = actual["models"]
        assert model["runtime_id"] == "llamacpp"
        assert model["prompt_tokens"] == prompt + 3 and model["completion_tokens"] == output + 2
        assert model["tokens"] == prompt + output + 5
        assert (model["prefill_tps"], model["generation_tps"]) == (30, 4)
        assert model["exact_calls"] == int(cost is not None)
        assert model["cost_usd"] == (cost or 0)
        assert "private" not in path.read_text()
        stamp = max(day["providers"]["local"]["last_request_at"]
                    for day in json.loads(path.read_text())["days"].values())
        control = CloudUsageTelemetry(str(reference), wall_clock=lambda: stamp)
        raw = {"cached_tokens": 2}
        if cost is not None:
            raw["cost_usd"] = cost
        control.record("local", "first.gguf", prompt, output, prompt + output, raw_usage=raw,
                       runtime_id="llamacpp", inference_time_s=live["time_to_last_token_s"],
                       ttft_ms=live["ttft_ms"], prefill_tps=40, generation_tps=5)
        assert_projection(actual, control.model_usage_snapshot(days=7))
        assert_projection(actual, CloudUsageTelemetry(str(path)).model_usage_snapshot(days=7))
    assert_gone(root)


@pytest.mark.parametrize("outcome", ["failed", "cancelled"])
def test_daily_local_incomplete_turn_keeps_runtime_without_speed_samples(tmp_path, simulator, outcome):
    root, _, _ = configure(tmp_path, simulator)
    (root / "gateway.case").write_text(f"{outcome}-timings")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, outcome, "incomplete local")
        frame(ws, "model:request_manifest", outcome=outcome)
        frame(ws, "run:settled", session_id=sid)
        model, = query(ws, "model:usage")["model_usage"]["models"]
        assert model["runtime_id"] == "llamacpp" and model[f"{outcome}_requests"] == 1
        assert model["tokens"] == model["performance_samples"] == 0
        assert model["prefill_tps"] is None and model["generation_tps"] is None
        day, = json.loads(cloud_path(tmp_path).read_text())["days"].values()
        assert day["providers"]["local"]["last_runtime_id"] == "llamacpp"
    assert_gone(root)

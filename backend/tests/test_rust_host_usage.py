"""Physical model accounting with disposable profiles and scripted loopback responses."""

from datetime import datetime, timedelta, timezone
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import sqlite3
from threading import Event, Thread
import time
from types import SimpleNamespace

import pytest

from model_runtime.usage_ledger import ModelUsageLedger
from observability.cloud_usage import CloudUsageTelemetry
from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")
MANIFESTS = "model:request_manifests"
HIDDEN = "private-value-omitted"


def query(ws, kind=MANIFESTS, **options):
    ws.send(json.dumps({"type": kind, **options}))
    return frame(ws, kind)


def ledger_path(root):
    return root / "data/model-usage.sqlite3"


def cloud_path(root):
    return root / "config/cloud_usage.json"


@pytest.fixture
def wire(tmp_path, provider):
    state = SimpleNamespace(sizes=[], partial=Event(), resume=Event(), block=False,
                            initial_usage={"prompt_tokens": 10, "prompt_tokens_details": {"cached_tokens": 4}},
                            price={"cost": 0}, fail=False, malformed=False, events=None, requests=[])

    class Billing(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            assert self.path == "/v1/chat/completions"
            size = int(self.headers["content-length"])
            state.sizes.append(size)
            state.requests.append(json.loads(self.rfile.read(size)))
            if state.fail:
                return self.send_error(429, HIDDEN)
            self.send_response(200)
            self.send_header("Content-type", "text/event-stream")
            self.send_header("x-ratelimit-limit-requests", "100")
            self.send_header("x-ratelimit-remaining-requests", "99")
            self.send_header("x-ratelimit-reset-requests", HIDDEN)
            self.send_header("x-fixture", HIDDEN)
            self.end_headers()

            def emit(event):
                self.wfile.write(f"data: {json.dumps(event)}\n\n".encode())
                self.wfile.flush()

            try:
                if state.events is not None:
                    for event in state.events:
                        emit(event)
                    self.wfile.write(b"data: [DONE]\n\n")
                    return
                emit({"id": "chatcmpl-fixture", "system_fingerprint": "fp_fixture",
                      "model": "model-rev", "model_revision": "2026-01",
                      "metadata": {"hidden": HIDDEN}, "error_text": HIDDEN,
                      "usage": state.initial_usage,
                      "choices": [{"index": 0, "delta": {"content": HIDDEN}}]})
                if state.block:
                    state.partial.set()
                    state.resume.wait(10)
                if state.malformed:
                    emit({"choices": [], "id": f"file:///{HIDDEN}", "model": str(tmp_path / HIDDEN),
                          "model_revision": f"sk-{HIDDEN}", "system_fingerprint": f"Bearer {HIDDEN}"})
                emit({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]})
                emit({"choices": [], "usage": {"completion_tokens": 6, "total_tokens": 16,
                                                "completion_tokens_details": {"reasoning_tokens": 2},
                                                **state.price}})
                self.wfile.write(b"data: [DONE]\n\n")
            except OSError:
                pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Billing)
    thread = Thread(target=server.serve_forever, kwargs={"poll_interval": .05}, daemon=True)
    thread.start()
    path = tmp_path / "config/llm_config.json"
    data = json.loads(path.read_bytes())
    data["cloud"]["custom_endpoints"][0]["base_url"] = f"http://127.0.0.1:{server.server_port}/v1"
    data["cloud"]["monthly_budget_usd"] = 1.5
    path.write_text(json.dumps(data))
    try:
        yield state
    finally:
        state.resume.set()
        server.shutdown()
        server.server_close()
        thread.join(2)


def assert_projection(got, expected):
    if isinstance(expected, dict):
        assert got.keys() == expected.keys()
        for key in expected:
            assert_projection(got[key], expected[key])
    elif isinstance(expected, list):
        assert len(got) == len(expected)
        if expected and isinstance(expected[0], dict) and "key" in expected[0]:
            expected, got = (sorted(rows, key=lambda row: row["key"]) for rows in (expected, got))
        for actual, reference in zip(got, expected):
            assert_projection(actual, reference)
    elif isinstance(expected, float):
        assert got == pytest.approx(expected, abs=1e-8)
    else:
        assert got == expected


def assert_snapshots(ws, root, days=7):
    cloud = CloudUsageTelemetry(str(cloud_path(root)))
    monthly = query(ws, "cloud:usage")["cloud_usage"]
    daily = query(ws, "model:usage", days=days)["model_usage"]
    assert_projection(monthly, cloud.snapshot(budget_usd=1.5, active_provider="custom-fixture"))
    assert_projection(daily, cloud.model_usage_snapshot(days=days))
    return monthly, daily


def test_usage_rollups_match_python_on_decimal_boundaries(tmp_path, provider):
    cloud = CloudUsageTelemetry(str(cloud_path(tmp_path)))
    cloud.record("local", "model.gguf", 4, 7, 11, inference_time_s=0.6064705, ttft_ms=2.675)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            daily = query(ws, "model:usage", days=1)["model_usage"]
            assert_projection(daily, cloud.model_usage_snapshot(days=1))
            assert daily["totals"]["inference_time_s"] == 0.606471
            assert daily["totals"]["avg_ttft_ms"] == 2.67
        host.shutdown()
    assert not provider.calls


@pytest.mark.parametrize("reason,outcome", [
    ("stop", "succeeded"), ("length", "failed"), ("aborted", "cancelled"),
])
def test_daily_retention_only_prunes_expired_utc_buckets_on_write(tmp_path, wire, reason, outcome):
    path = cloud_path(tmp_path)
    now = datetime.now(timezone.utc)
    expired = now - timedelta(days=46)
    kept = now - timedelta(days=44)
    for stamp in (expired, kept):
        cloud = CloudUsageTelemetry(str(path), wall_clock=stamp.timestamp)
        cloud.record("local", "legacy.gguf", 3, 2, 5, runtime_id="llamacpp",
                     inference_time_s=1, prefill_tps=30, generation_tps=20)
    seed = json.loads(path.read_text())
    seed["limits"]["other"] = {"health": "operational"}
    seed["days"]["2020-2-1"] = {"legacy": True}
    seed["days"]["2020-02-31"] = {"untouched": True}
    seed["extension"] = {"schema": 2}
    path.write_text(json.dumps(seed))
    before = path.read_bytes()
    wire.events = [{"choices": [{"delta": {"content": "one"}, "finish_reason": reason}],
                    "usage": {"prompt_tokens": 6, "completion_tokens": 3}}]
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        assert query(ws, "model:usage", days=45)["model_usage"]["totals"]["requests"] == 1
        assert path.read_bytes() == before
        submit(ws, sid, "retention", "one attempt")
        frame(ws, "model:request_manifest", outcome=outcome)
        frame(ws, "run:settled", session_id=sid)
        saved = json.loads(path.read_text())
        assert expired.date().isoformat() not in saved["days"]
        for key in (kept.date().isoformat(), "2020-2-1", "2020-02-31"):
            assert saved["days"][key] == seed["days"][key]
        assert saved["limits"]["other"] == seed["limits"]["other"]
        assert saved["extension"] == seed["extension"]
        daily = query(ws, "model:usage", days=45)["model_usage"]
        assert daily["totals"]["requests"] == 2
        assert_projection(daily, CloudUsageTelemetry(str(path)).model_usage_snapshot(days=45))


def test_durable_cost_identity_and_python_rollup_compatibility(tmp_path, wire):
    older = CloudUsageTelemetry(str(cloud_path(tmp_path)))
    older.record("anthropic", "one", raw_usage={
        "input_tokens": 42, "output_tokens": 4, "cache_creation_input_tokens": 10, "cache_read_input_tokens": 3,
    }, inference_time_s=0.5, ttft_ms=100., prefill_tps=3., generation_tps=5.)
    older.record("local", "model.gguf", 5, 6, 11, inference_time_s=0.1, runtime_id="llamacpp")
    older.record_outcome("local", "model.gguf", status="cancelled")
    ledger = ModelUsageLedger(ledger_path(tmp_path))
    ledger.record({"manifest_id": "mreq_legacy", "logical_call_id": "past",
                   "run": {"session_id": "prior", "run_id": "legacy-run"},
                   "route": {"model": "Model Ω", "provider": "fixture"}})
    ledger.patch_usage("mreq_legacy", {"total_tokens": 21, "reported_fields": ["total_tokens"]})
    ledger.patch_terminal("mreq_legacy", outcome="succeeded", duration_s=1)
    before, totals = ledger.get("mreq_legacy"), ledger.totals()
    with sqlite3.connect(ledger_path(tmp_path)) as db:
        db.executescript("DROP TABLE model_usage_rollup_v2; DROP TABLE model_usage_meta;")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            assert query(ws)["items"] == []
            _, seeded = assert_snapshots(ws, tmp_path, days=1)
            assert seeded["totals"]["requests"] == 3
            wire.malformed = True
            for ticket, price in [("zero", {"cost": 0}), ("paid", {"cost_in_usd_ticks": 1_000_000}), ("unspecified", {})]:
                wire.price = price
                submit(ws, sid, ticket, HIDDEN)
                assert finish(ws, sid, ticket) == HIDDEN
            manifests = query(ws)
            assert manifests["usage_scope"] == "router_lifetime"
            assert manifests["usage_ledger_available"] and manifests["usage_ledger_failures"] == 0
            assert manifests["usage_totals"]["calls"] == 3
            assert manifests["usage_totals"]["total_tokens"] == 48
            assert manifests["usage_totals"]["cached_input_tokens"] == 12
            meter = query(ws, "chat:context", id=sid, request_id="meter")
            assert meter["manifest_id"] == manifests["items"][-1]["manifest_id"]
            assert meter["used_tokens"] == 10 and meter["cached_input_tokens"] == 4
            assert meter["cached_input_tokens_reported"] is True
            assert sum(item["tokens"] for item in meter["categories"]) == 10
            assert HIDDEN not in json.dumps(meter)
            assert len(set(item["manifest_id"] for item in manifests["items"])) == 3
            assert HIDDEN not in json.dumps(manifests)
            for item, size in zip(manifests["items"], wire.sizes, strict=True):
                assert item["type"] == "model:request_manifest" and item["run"]["session_id"] == sid
                assert item["route"]["provider_generation_id"] == "chatcmpl-fixture"
                assert item["route"]["provider_returned_model_id"] == "model-rev"
                assert item["route"]["system_fingerprint"] == "fp_fixture"
                assert item["route"]["model_revision"] == "2026-01"
                assert item["usage"]["reasoning_tokens"] == 2
                assert item["request"]["wire_body_bytes"] == size
                assert not item["privacy"]["headers_stored"] and not item["privacy"]["prompt_text_stored"]
                assert item["outcome"] == "succeeded"
            assert [item["usage"].get("cost_usd") for item in manifests["items"]] == [0.0, .0001, None]
            monthly, daily = assert_snapshots(ws, tmp_path, days=7)
            assert monthly["total"]["cost_status"] == "partial"
            assert monthly["providers"]["custom-fixture"]["limits"]["requests"]["used"] == 1
            assert daily["totals"]["requests"] == 6
            assert query(ws, "model:usage", days=100)["model_usage"]["days"] == 45
            assert query(ws, "model:usage", days="bad")["model_usage"]["days"] == 30
        host.shutdown()
    ledger = ModelUsageLedger(ledger_path(tmp_path))
    assert ledger.get("mreq_legacy") == before
    assert ledger.totals()["total_tokens"] == totals["total_tokens"] + 48
    assert len(ledger.groups("model")) == 2
    assert [json.loads(row["identity"]) for row in ledger.groups("model")][-1] == ["fixture", "Model Ω"]
    scoped = ledger.totals(session_id=sid)
    assert scoped["requests"] == 3 and scoped["usage_observed_requests"] == 3
    assert scoped["cost_usd_known_requests"] == scoped["cost_usd_reported_requests"] == 2
    assert scoped["cost_usd"] == .0001
    rows = ledger.read(session_id=sid)["items"]
    assert HIDDEN not in json.dumps(rows) and HIDDEN not in cloud_path(tmp_path).read_text()
    assert all(item["response"]["provider_generation_id"] == "chatcmpl-fixture" for item in rows)


def test_detached_manifest_isolation_drilldown_and_restart(tmp_path, wire):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            first = native_session(ws)
            submit(ws, first, "one", "private from first")
            finish(ws, first, "one")
            receipt = query(ws)["items"][0]
            identity = receipt["manifest_id"]
            ws.send('{"type":"chat:session:new","request_id":"new"}')
            second = frame(ws, "chat:session")["navigation"]["effective_id"]
            assert second != first
            submit(ws, second, "two", "private from second")
            finish(ws, second, "two")
            assert query(ws, manifest_id=identity)["items"] == [receipt]
            assert not query(ws, manifest_id="mreq_missing")["items"]
        with host.ws(f"&view_role=detached_chat&view_chat_id={second}") as detached:
            assert native_session(detached) == second
            rows = query(detached)
            assert rows["usage_totals"]["calls"] == 1
            assert [row["run"]["session_id"] for row in rows["items"]] == [second]
            assert not query(detached, manifest_id=identity)["items"]
            for name in ("cloud:usage", "model:usage"):
                detached.send(json.dumps({"type": name}))
                frame(detached, "error", error="main_deck_required")
            detached.send(json.dumps({"type": MANIFESTS, "manifest_id": identity, "session_id": first}))
            frame(detached, "error", error="detached_chat_owner_mismatch")
        host.shutdown()
    with sqlite3.connect(ledger_path(tmp_path)) as db:
        db.execute("UPDATE model_usage_request SET response_json=json_set(response_json, '$.arbitrary', ?, "
                   "'$.system_fingerprint', ?), metadata_json=json_set(metadata_json, '$.request', ?) "
                   "WHERE manifest_id=?", (HIDDEN, "sk-" + HIDDEN, HIDDEN, identity))
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            assert not query(ws)["items"]
            assert not query(ws, manifest_id=identity)["items"]
            assert not query(ws, session_id=second, manifest_id=identity)["items"]
            durable = query(ws, session_id=first, manifest_id=identity)["items"]
            assert len(durable) == 1 and durable[0]["usage"]["total_tokens"] == 16
            assert durable[0]["route"]["provider_generation_id"] == "chatcmpl-fixture"
            assert HIDDEN not in json.dumps(durable)
        with host.ws(f"&view_role=detached_chat&view_chat_id={second}") as detached:
            native_session(detached)
            assert query(detached, manifest_id=identity)["items"] == []
        host.shutdown()
    assert len(wire.sizes) == 2


def test_partial_cancel_failure_and_never_dispatch_rejected_input(tmp_path, wire):
    wire.block = True
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            submit(ws, sid, "pending", "hold")
            turn = frame(ws, "start", ticket_id="pending")
            captured = frame(ws, "model:request_manifest", outcome="pending")
            assert captured["run"]["run_id"] == turn["run_id"]
            assert wire.partial.wait(4)
            ledger = ModelUsageLedger(ledger_path(tmp_path))
            identity = captured["manifest_id"]
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline and ledger.get(identity)["usage"] is None:
                time.sleep(.025)
            partial = ledger.get(identity)
            assert partial["usage"]["input_tokens"] == 10
            assert partial["usage"]["output_tokens"] is None
            assert partial["finished_at"] is None
            ws.send(json.dumps({"type": "cancel", "session_id": sid, "run_id": turn["run_id"],
                                "admission_id": turn["admission_id"]}))
            frame(ws, "done", status="cancelled")
            frame(ws, "run:settled", session_id=sid)
            wire.resume.set()
            assert ledger.get(identity)["outcome"] == "cancelled"
            assert ledger.get(identity)["usage"]["output_tokens"] is None
            wire.fail = True
            submit(ws, sid, "attempt", "blocked")
            frame(ws, "done", status="error")
            frame(ws, "run:settled", session_id=sid)
            submit(ws, sid, "oversize", "long private text " * 20000)
            frame(ws, "done", status="error")
            frame(ws, "run:settled", session_id=sid)
            records = ledger.read(session_id=sid)["items"]
            assert [row["outcome"] for row in records] == ["cancelled", "failed"]
            assert records[1]["usage"] is None
            assert len(wire.sizes) == 2
            totals = ledger.totals(session_id=sid)
            assert totals["requests"] == 2 and totals["usage_observed_requests"] == 1
            assert totals["input_tokens"] == 10 and totals["output_tokens"] is None
            monthly, daily = assert_snapshots(ws, tmp_path, days=1)
            assert monthly["providers"]["custom-fixture"]["limits"]["status_code"] == 429
            assert daily["totals"]["cancelled_requests"] == daily["totals"]["failed_requests"] == 1
            assert daily["totals"]["successful_requests"] == 0
            assert HIDDEN not in json.dumps(query(ws))
        host.shutdown()


@pytest.mark.parametrize("finish_reason,disposition,outcome", [
    ("length", "truncated", "failed"),
    ("max_tokens", "truncated_tools", "failed"),
    ("content_filter", "error", "failed"),
    ("aborted", "aborted", "cancelled"),
    ("stop", "empty", "failed"),
])
def test_incomplete_replies_preserve_partial_usage_without_success(tmp_path, wire, finish_reason, disposition, outcome):
    delta = {} if disposition == "empty" else {"content": "unfinished"}
    if disposition == "truncated_tools":
        delta = {"tool_calls": [{"type": "function", "index": 0, "id": "held",
                                  "function": {"name": "ipython", "arguments":
                                               json.dumps({"code": "print('must not run')", "category": "build"})}}]}
    wire.events = [
        {"choices": [{"index": 0, "delta": delta}], "usage": {"prompt_tokens": 7}},
        {"choices": [{"index": 0, "delta": {}, "finish_reason": finish_reason}]},
    ]
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            submit(ws, sid, "incomplete", "one attempt")
            receipt = frame(ws, "model:request_manifest", outcome=outcome)
            done = frame(ws, "done", status="error")
            frame(ws, "run:settled", session_id=sid)
            if disposition == "truncated_tools":
                assert "No calls from that response ran" in done["text"]
            assert receipt["route"]["disposition"] == disposition
            saved = ModelUsageLedger(ledger_path(tmp_path)).get(receipt["manifest_id"])
            assert saved["outcome"] == outcome and saved["response"]["disposition"] == disposition
            assert saved["usage"]["input_tokens"] == 7 and saved["usage"]["output_tokens"] is None
            _, daily = assert_snapshots(ws, tmp_path, days=1)
            assert daily["totals"]["successful_requests"] == 0
            assert daily["totals"][outcome + "_requests"] == 1
            assert len(wire.sizes) == 1
        host.shutdown()


@pytest.mark.parametrize("failed", [False, True])
def test_only_public_summaries_are_visible_and_never_replayed(tmp_path, wire, failed):
    private = "private-replay-only"
    wire.events = [
        {"choices": [{"index": 0, "delta": {"reasoning": private, "reasoning_details": [
            {"type": "reasoning.encrypted", "data": private}, {"type": "reasoning.text", "text": private},
            {"type": "reasoning.summary", "summary": "Public outline "}]}}]},
        {"choices": [{"index": 0, "delta": {"reasoning_details": [
            {"type": "reasoning.summary", "summary": "範囲"}]}}]},
        {"error": {"code": 503, "message": private}} if failed else
        {"choices": [{"index": 0, "delta": {"content": "complete"}, "finish_reason": "stop"}]},
    ]
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            submit(ws, sid, "summary", "one attempt")
            start = frame(ws, "start", ticket_id="summary")
            frames = []
            while True:
                event = json.loads(ws.recv(timeout=8))
                assert private not in json.dumps(event)
                if event["type"] == "thinking":
                    frames.append(event)
                if event["type"] == "run:settled":
                    break
            assert len(frames) >= 2
            assert all(row["run_id"] == start["run_id"] and row["session_id"] == sid and
                       row["admission_id"] == start["admission_id"] and row["segment"] == 1 and
                       row["summary_source"] == "provider_summary" and
                       row["summary_id"] == frames[0]["summary_id"] for row in frames)
            assert all(a["summary_revision"] < b["summary_revision"] for a, b in zip(frames, frames[1:]))
            assert frames[-1]["status"] == ("discarded" if failed else "done")
            assert frames[-1]["text"] == ("" if failed else "Public outline 範囲")
            assert "Public outline" not in json.dumps(query(ws))
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
            history = frame(ws, "chat:session")["session"]
            assert private not in json.dumps(history)
            assert ("Public outline" in json.dumps(history)) == (not failed)
            wire.events = [{"choices": [{"index": 0, "delta": {"content": "next"}, "finish_reason": "stop"}]}]
            submit(ws, sid, "second", "continue")
            assert finish(ws, sid, "second") == "next"
            assert len(wire.requests) == 2
            assert all(s not in json.dumps(wire.requests[1]) for s in [private, "Public outline"])
        host.shutdown()


def test_http_success_with_stream_failure_keeps_status_and_redacts_error(tmp_path, wire):
    wire.events = [{"error": {"status_code": "429", "message": HIDDEN, "metadata": {
        "retry_after": "900000", "secret": HIDDEN}}, "usage": {"completion_tokens": 3}}]
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            submit(ws, sid, "embedded", "one attempt")
            receipt = frame(ws, "model:request_manifest", outcome="failed")
            frame(ws, "done", status="error")
            frame(ws, "run:settled", session_id=sid)
            monthly, daily = assert_snapshots(ws, tmp_path, days=1)
            limits = monthly["providers"]["custom-fixture"]["limits"]
            assert limits["health"] == "throttled" and limits["retry_after"] == "14400"
            assert limits["status_code"] == 200 and limits["stream_status_code"] == 429
            assert receipt["usage"]["output_tokens"] == 3
            assert daily["totals"]["failed_requests"] == 1
            assert HIDDEN not in json.dumps([monthly, daily, receipt, query(ws)])
            assert HIDDEN not in cloud_path(tmp_path).read_text()
            assert len(wire.sizes) == 1
        host.shutdown()


def test_invalid_legacy_records_do_not_block_chat_or_get_overwritten(tmp_path, provider):
    ledger_path(tmp_path).parent.mkdir(parents=True, exist_ok=True)
    ledger_path(tmp_path).write_bytes(b"unreadable database")
    cloud_path(tmp_path).write_bytes(b"broken json")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            submit(ws, sid, "one", "hello")
            assert finish(ws, sid, "one") == "Answer from test-A"
            manifests = query(ws)
            assert manifests["usage_ledger_available"] is False
            assert manifests["usage_ledger_failures"] >= 1
            assert len(manifests["items"]) == len(provider.calls) == 1
            ws.send('{"type":"cloud:usage"}')
            frame(ws, "error", error="usage_unavailable")
        host.shutdown()
    assert ledger_path(tmp_path).read_bytes() == b"unreadable database"
    assert cloud_path(tmp_path).read_bytes() == b"broken json"


def test_recent_window_eviction_and_deleted_chat_is_not_readable(tmp_path, wire):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            removed = native_session(ws)
            submit(ws, removed, "first", "hello")
            finish(ws, removed, "first")
            gone = query(ws)["items"][0]["manifest_id"]
            ws.send('{"type":"chat:session:new","request_id":"new"}')
            sid = frame(ws, "chat:session")["navigation"]["effective_id"]
            assert sid != removed
            ws.send(json.dumps({"type": "chat:session:delete", "id": removed, "request_id": "remove"}))
            frame(ws, "chat:session:deleted", request_id="remove")
            frame(ws, "chat:session")
            assert not query(ws)["items"]
            ws.send(json.dumps({"type": MANIFESTS, "session_id": removed, "manifest_id": gone}))
            frame(ws, "error", error="invalid_session_id")
            for count in range(33):
                ticket = f"turn-{count}"
                submit(ws, sid, ticket, "hello")
                assert finish(ws, sid, ticket) == HIDDEN
                if count == 0:
                    oldest = query(ws)["items"][0]["manifest_id"]
            recent = query(ws)
            assert len(recent["items"]) == 32
            assert recent["usage_totals"]["calls"] == 34
            assert not query(ws, manifest_id=oldest)["items"]
            scoped = query(ws, manifest_id=oldest, session_id=sid)
            assert scoped["usage_totals"]["calls"] == 32
            assert [item["manifest_id"] for item in scoped["items"]] == [oldest]
            assert HIDDEN not in json.dumps(scoped)
        host.shutdown()
    assert len(wire.sizes) == 34
    assert ModelUsageLedger(ledger_path(tmp_path)).get(gone)["outcome"] == "succeeded"

"""Physical model accounting with disposable profiles and scripted loopback responses."""

from datetime import datetime, timedelta, timezone
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import sqlite3
from threading import Event, Thread
import time
from types import SimpleNamespace

import pytest

from contextlib import closing
from tests.host.test_host import BINARY, finish, frame, native_session, provider, running, submit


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
                    events = state.events(len(state.requests)) if callable(state.events) else state.events
                    for event in events:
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


def assert_snapshots(ws, days=7):
    monthly = query(ws, "cloud:usage")["cloud_usage"]
    daily = query(ws, "model:usage", days=days)["model_usage"]
    assert HIDDEN not in json.dumps([monthly, daily])
    return monthly, daily


def usage_rows(path, *, manifest=None, chat=None):
    """Read durable rows independently of the host's live projections."""
    with closing(sqlite3.connect(path)) as db:
        db.row_factory = sqlite3.Row
        rows = db.execute(
            "SELECT * FROM model_usage_request WHERE (? IS NULL OR manifest_id=?) "
            "AND (? IS NULL OR session_id=?) ORDER BY ordinal", (manifest, manifest, chat, chat))
        return [{**row, "response": json.loads(row["response_json"]),
                 "usage": json.loads(row["usage_json"]) if row["usage_json"] else None} for row in rows]


@pytest.mark.parametrize("disposition", ["invalid_tools", "truncated", "truncated_tools"])
@pytest.mark.parametrize("correct", [False, True])
def test_correction_has_one_separate_receipt_and_never_runs_a_rejected_sibling(tmp_path, wire, disposition, correct):
    def stream(attempt):
        usage = {"prompt_tokens": 20, "completion_tokens": 8}
        delta = {}
        reason = "length"
        if attempt > 1 and correct:
            delta = {"content": "short answer"}
            reason = "stop"
        elif disposition != "truncated":
            delta["tool_calls"] = [
                {"index": 0, "type": "function", "id": "first",
                 "function": {"name": "ipython", "arguments": json.dumps({"category": "build"})}}
            ]
            if disposition == "invalid_tools":
                reason = "tool_calls"
                delta["tool_calls"].append({
                    "index": 1, "type": "function", "id": "second",
                    "function": {"name": "ipython", "arguments": json.dumps({"code": ""})},
                })
        return [
            {"choices": [{"index": 0, "delta": delta}]},
            {"choices": [{"index": 0, "delta": {}, "finish_reason": reason}], "usage": usage},
        ]

    wire.events = stream
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            submit(ws, sid, "correct", "test a complete answer")
            start = frame(ws, "start", ticket_id="correct")
            events = []
            while True:
                event = json.loads(ws.recv(timeout=8))
                events.append(event)
                if event["type"] == "run:settled" and event["run_id"] == start["run_id"]:
                    break
            assert not any(event.get("event") in {"tool:start", "tool:result"} for event in events)
            done, = [event for event in events if event["type"] == "done"]
            assert done["status"] == ("ok" if correct else "error")
            attempts = [e for e in events if e["type"] == "model:request_manifest" and e["outcome"] != "pending"]
            assert [e["route"]["retry_kind"] for e in attempts] == ["initial", "correction"]
            assert len(wire.requests) == 2
            first, second = wire.requests
            assert first["model"] == second["model"]
            assert second["messages"][:-1] == first["messages"]
            assert second["messages"][-1]["role"] == "system"
            assert "shorter" in second["messages"][-1]["content"]
            rows = usage_rows(ledger_path(tmp_path), chat=sid)
            assert [r["manifest_id"] for r in rows] == [e["manifest_id"] for e in attempts]
            assert [r["outcome"] for r in rows] == ["failed", "succeeded" if correct else "failed"]
            assert [r["response"]["disposition"] for r in rows] == [disposition, "stop" if correct else disposition]
            assert [r["usage"]["output_tokens"] for r in rows] == [8, 8]
            assert json.loads(rows[1]["metadata_json"])["retry_kind"] == "correction"
        host.shutdown()


def test_correction_reuses_only_rejected_ids_and_keeps_prior_receipts_on_restart(tmp_path, wire):
    def stream(attempt):
        if attempt <= 3:
            identity = "before" if attempt == 1 else "after"
            category = "build" if attempt == 1 else "explore"
            calls = [{"index": 0, "id": identity, "type": "function",
                      "function": {"name": "ipython", "arguments": json.dumps({"category": category})}}]
            if attempt == 2:
                calls.append({"index": 1, "id": "invalid", "type": "function",
                              "function": {"name": "ipython", "arguments": "{}"}})
            delta, reason = {"tool_calls": calls}, "tool_calls"
        else:
            delta, reason = {"content": "complete"}, "stop"
        return [
            {"choices": [{"index": 0, "delta": delta}]},
            {"choices": [{"index": 0, "delta": {}, "finish_reason": reason}],
             "usage": {"prompt_tokens": 20, "completion_tokens": 8}},
        ]

    wire.events = stream
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            submit(ws, sid, "correct-once", "select categories")
            assert finish(ws, sid, "correct-once") == "complete"
            assert len(wire.requests) == 4
            assert [[row["tool_call_id"] for row in req["messages"] if row["role"] == "tool"]
                    for req in wire.requests] == [[], ["before"], ["before"], ["before", "after"]]
            assert "shorter" in wire.requests[2]["messages"][-1]["content"]
            assert wire.requests[2]["messages"][-1] not in wire.requests[3]["messages"]
            rows = usage_rows(ledger_path(tmp_path), chat=sid)
            assert [r["outcome"] for r in rows] == ["succeeded", "failed", "succeeded", "succeeded"]
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            for row in rows:
                stored, = query(ws, session_id=sid, manifest_id=row["manifest_id"])["items"]
                assert stored["outcome"] == row["outcome"]
                assert (stored["route"].get("retry_kind") == "correction") == (row == rows[2])
            assert len(wire.requests) == 4
        host.shutdown()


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
            ledger = ledger_path(tmp_path)
            identity = captured["manifest_id"]
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline and usage_rows(ledger, manifest=identity)[0]["usage"] is None:
                time.sleep(.025)
            partial = usage_rows(ledger, manifest=identity)[0]
            assert partial["usage"]["input_tokens"] == 10
            assert partial["usage"]["output_tokens"] is None
            assert partial["finished_at"] is None
            ws.send(json.dumps({"type": "cancel", "session_id": sid, "run_id": turn["run_id"],
                                "admission_id": turn["admission_id"]}))
            frame(ws, "done", status="cancelled")
            frame(ws, "run:settled", session_id=sid)
            wire.resume.set()
            assert usage_rows(ledger, manifest=identity)[0]["outcome"] == "cancelled"
            assert usage_rows(ledger, manifest=identity)[0]["usage"]["output_tokens"] is None
            wire.fail = True
            submit(ws, sid, "attempt", "blocked")
            frame(ws, "done", status="error")
            frame(ws, "run:settled", session_id=sid)
            submit(ws, sid, "oversize", "long private text " * 20000)
            frame(ws, "done", status="error")
            frame(ws, "run:settled", session_id=sid)
            records = usage_rows(ledger, chat=sid)
            assert [row["outcome"] for row in records] == ["cancelled", "failed"]
            assert records[1]["usage"] is None
            assert len(wire.sizes) == 2
            assert records[0]["usage"]["input_tokens"] == 10
            monthly, daily = assert_snapshots(ws, days=1)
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
            saved = usage_rows(ledger_path(tmp_path), manifest=receipt["manifest_id"])[0]
            assert saved["outcome"] == outcome and saved["response"]["disposition"] == disposition
            assert saved["usage"]["input_tokens"] == 7 and saved["usage"]["output_tokens"] is None
            _, daily = assert_snapshots(ws, days=1)
            assert daily["totals"]["successful_requests"] == 0
            assert daily["totals"][outcome + "_requests"] == 1
            assert len(wire.sizes) == 1
        host.shutdown()


@pytest.mark.parametrize("failed", [False, True])
def test_visible_reasoning_and_summaries_exclude_private_data_and_are_never_replayed(tmp_path, wire, failed):
    private = "private-replay-only"
    visible = {"provider_reasoning": "Visible explanation", "provider_summary": "Public outline 範囲"}
    markers = [private, visible["provider_reasoning"], "Public outline"]
    wire.events = [
        {"choices": [{"index": 0, "delta": {"private": True, "reasoning": private}}]},
        {"choices": [{"index": 0, "delta": {"reasoning": visible["provider_reasoning"]}}]},
        {"choices": [{"index": 0, "delta": {"reasoning_details": [
            {"type": "reasoning.encrypted", "data": private},
            {"type": "reasoning.text", "text": private, "private": True},
            {"type": "reasoning.text", "text": private, "redacted": True},
            {"type": "reasoning.summary", "summary": private, "encrypted": True},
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
            assert {row["summary_source"] for row in frames} == set(visible)
            assert all(row["run_id"] == start["run_id"] and row["session_id"] == sid and
                       row["admission_id"] == start["admission_id"] and row["segment"] == 1 for row in frames)
            assert len({row["summary_id"] for row in frames}) == len(visible)
            for source, detail in visible.items():
                pages = [row for row in frames if row["summary_source"] == source]
                assert len(pages) >= 2
                assert all(row["summary_id"] == pages[0]["summary_id"] for row in pages)
                assert all(a["summary_revision"] < b["summary_revision"] for a, b in zip(pages, pages[1:]))
                assert pages[-1]["status"] == ("discarded" if failed else "done")
                assert pages[-1]["text"] == ("" if failed else detail)
            manifest = json.dumps(query(ws))
            assert all(text not in manifest for text in markers)
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
            history = json.dumps(frame(ws, "chat:session")["session"], ensure_ascii=False)
            if failed:
                assert all(text not in history for text in markers)
            else:
                assert private not in history
                assert all(text in history for text in visible.values())
            wire.events = [{"choices": [{"index": 0, "delta": {"content": "next"}, "finish_reason": "stop"}]}]
            submit(ws, sid, "second", "continue")
            assert finish(ws, sid, "second") == "next"
            assert len(wire.requests) == 2
            next_request = json.dumps(wire.requests[1])
            assert all(text not in next_request for text in markers)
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
            monthly, daily = assert_snapshots(ws, days=1)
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
    assert usage_rows(ledger_path(tmp_path), manifest=gone)[0]["outcome"] == "succeeded"

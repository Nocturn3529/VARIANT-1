"""A manual usage read separates profile totals from the current chat's recent requests."""

from datetime import date
import json

import pytest

from observability.cloud_usage import CloudUsageTelemetry
from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit
from tests.test_rust_host_usage import HIDDEN, cloud_path, ledger_path, query, wire

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
KIND = "model:usage:summary"


def report(ws, sid, request="refresh", days=7):
    reply = query(ws, KIND, session_id=sid, request_id=request, days=days)
    assert reply["ok"] is True and reply["session_id"] == sid
    assert reply["request_id"] == request and reply["days"] == days
    result = reply["result"]
    assert result["schema"] == "variant1.usage-summary.v1"
    assert set(result) == {"schema", "totals", "start", "end", "recent",
                           "ledger_available", "ledger_failures", "aggregate_incomplete"}
    assert (date.fromisoformat(result["end"]) - date.fromisoformat(result["start"])).days + 1 == days
    assert HIDDEN not in json.dumps(result)
    return result


def test_report_is_manual_and_uses_the_profile_calendar_without_a_request(tmp_path, provider):
    cloud = CloudUsageTelemetry(str(cloud_path(tmp_path)))
    cloud.record("local", HIDDEN, 4, 7, 11)
    prior = cloud_path(tmp_path).read_bytes()
    for mode in ("native", "native-trial"):
        with running(tmp_path, mode=mode) as host, host.ws() as ws:
            hello = frame(ws, "hello")
            assert hello["usage_summary"] is True
            ws.send('{"type":"chat:sessions"}')
            sid = frame(ws, "chat:sessions")["active_id"]
            ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
            assert frame(ws, "chat:session")["session"]["id"] == sid
            for days in (1, 7, 30):
                result = report(ws, sid, f"read{days}", days)
                assert result["recent"] == [] and result["aggregate_incomplete"] is False
                totals = result["totals"]
                assert totals["requests"] == totals["successful_requests"] == totals["local_requests"] == 1
                assert totals["cloud_requests"] == totals["failed_requests"] == totals["cancelled_requests"] == 0
                assert totals["tokens"] == 11
                assert totals["cost_status"] == "unavailable" and totals["cost_usd"] is None
            host.shutdown()
    assert not provider.calls and cloud_path(tmp_path).read_bytes() == prior


def test_attempts_are_redacted_chat_local_and_cleared_on_restart(tmp_path, wire):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            first = native_session(ws)
            submit(ws, first, "private-a", HIDDEN)
            assert finish(ws, first, "private-a") == HIDDEN
            result = report(ws, first)
            assert result["ledger_available"] and result["ledger_failures"] == 0
            assert result["totals"]["cost_status"] == "exact" and result["totals"]["cost_usd"] == 0
            assert result["recent"] == [
                {"category": "agent", "route": "cloud", "outcome": "succeeded", "total_tokens": 16, "images": 0}
            ]
            ws.send('{"type":"chat:session:new","request_id":"new"}')
            second = frame(ws, "chat:session")["navigation"]["effective_id"]
            assert first != second and report(ws, second)["recent"] == []
            stale = query(ws, KIND, session_id=first, request_id="old", days=7)
            assert stale["ok"] is False and "result" not in stale
            wire.price = {}
            submit(ws, second, "private-b", HIDDEN)
            assert finish(ws, second, "private-b") == HIDDEN
            result = report(ws, second)
            assert len(result["recent"]) == 1 and result["totals"]["cloud_requests"] == 2
            assert result["totals"]["cost_status"] == "partial" and result["totals"]["cost_usd"] == 0
            assert result["aggregate_incomplete"] is False
        with host.ws(f"&view_role=detached_chat&view_chat_id={second}") as detached:
            assert frame(detached, "hello")["usage_summary"] is False
            blocked = query(detached, KIND, request_id="read", session_id=second, days=1)
            assert blocked["ok"] is False and "result" not in blocked
        host.shutdown()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        result = report(ws, native_session(ws))
        assert result["recent"] == [] and result["totals"]["requests"] == 2
        host.shutdown()
    assert len(wire.requests) == 2


def test_reads_have_no_implicit_scope_or_days(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        current = {"request_id": "read", "session_id": sid, "days": 1}
        for patch in ({"session_id": ""}, {"request_id": "id with spaces"}, {"request_id": "x" * 129},
                      {"chat_id": sid}, {"days": None}, {"days": True}, {"days": 2}, {"days": "1"}):
            denied = query(ws, KIND, **(current | patch))
            assert denied["ok"] is False and "result" not in denied
        host.shutdown()
    assert not provider.calls


def test_damaged_usage_never_becomes_a_false_empty_success(tmp_path, provider):
    ledger_path(tmp_path).parent.mkdir(parents=True, exist_ok=True)
    ledger_path(tmp_path).write_bytes(b"not a ledger")
    cloud_path(tmp_path).write_bytes(b"not an aggregate")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "one", HIDDEN)
        finish(ws, sid, "one")
        denied = query(ws, KIND, request_id="broken", session_id=sid, days=7)
        assert denied["ok"] is False and "result" not in denied
        assert cloud_path(tmp_path).read_bytes() == b"not an aggregate"
        cloud_path(tmp_path).write_text('{"version":3,"days":{}}')
        result = report(ws, sid)
        assert result["ledger_available"] is False and result["ledger_failures"] >= 1
        assert result["aggregate_incomplete"] and len(result["recent"]) == 1
        host.shutdown()
    assert len(provider.calls) == 1

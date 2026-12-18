"""Scoped native provider recovery with a disposable profile and scripted loopback wire."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import Event, Thread
from types import SimpleNamespace
import time

import pytest

import provider_recovery_settings as reference
from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")

PRIMARY = {"mode": "cloud", "provider": "custom-fixture", "model": "test-A"}
BACKUP = {**PRIMARY, "model": "test-B"}
HIDDEN = "private-provider-field"


def config_file(root):
    return root / "config/llm_config.json"


def snapshot(config):
    return reference.snapshot(SimpleNamespace(provider_recovery_policy=lambda: config))


def command(ws, op, request="read", **data):
    packet = {"type": f"provider-recovery:{op}", **data}
    if request is not None:
        packet["request_id"] = request
    ws.send(json.dumps(packet))
    reply = frame(ws, "provider-recovery:result", operation=op)
    assert reply["request_id"] == (request or "").strip()[:512]
    assert HIDDEN not in json.dumps(reply)
    return reply


def get(ws):
    reply = command(ws, "get")
    assert reply["ok"] is True
    return reply["result"]


def save(ws, config, revision=None):
    revision = revision if revision is not None else get(ws)["revision"]
    reply = command(ws, "set", "save", expected_revision=revision, config=config)
    assert reply["ok"] is True
    result = reply["result"]
    expected = snapshot(config)
    assert {key: result[key] for key in expected} == expected
    return result


def test_recovery_revision_authority_and_profile_roundtrip(tmp_path, provider):
    path = config_file(tmp_path)
    prior = json.loads(path.read_bytes())
    prior["unrelated"] = {"retained": HIDDEN}
    path.write_text(json.dumps(prior))
    with running(tmp_path, mode="native") as host:
        with host.ws() as first, host.ws() as second:
            sid = native_session(first)
            native_session(second)
            before = get(first)
            assert before["revision"] == snapshot({})["revision"]
            assert before["config"]["enabled"] is False and get(second) == before
            options = {"enabled": True, "max_attempts": 12, "max_wait_seconds": .00001,
                       "fallback_routes": [BACKUP, {"provider": " custom-fixture ", "model": " test-B "},
                                           {"provider": "openrouter", "model": "stealth/space-bunny-alpha",
                                            "reasoning_effort": "max"}],
                       "auxiliary_routes": {
                           "vision": [{"mode": "local", "model": "Ä雪🚀.gguf"}],
                           "internal_prose": [{"provider": "kimi-coding", "model": "kimi-k2.6",
                                               "reasoning_enabled": False}],
                           "internal_json": []}}
            after = save(first, options, before["revision"])
            assert len(after["config"]["fallback_routes"]) == 2
            assert after["capabilities"]["manual_offers"] and not after["capabilities"]["automatic_retry"]
            assert not after["capabilities"]["auxiliary_dispatch"]
            conflict = command(second, "set", "stale", expected_revision=before["revision"], config={})
            assert conflict["ok"] is False and conflict["error"]["code"] == "revision_conflict"
            assert get(second) == after
            first.send(json.dumps({"type": "model:options", "id": sid, "request_id": "pinned"}))
            assert frame(first, "model:options", request_id="pinned")["current"]["model"] == "test-A"
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
            native_session(detached)
            for op in ("set", "get"):
                denied = command(detached, op, "denied", expected_revision=after["revision"], config={})
                assert denied["ok"] is False and denied["error"]["code"] == "main_deck_required"
        host.shutdown()
    settings = json.loads(path.read_bytes())
    assert settings.pop("provider_recovery") == after["config"]
    assert settings.pop("provider_recovery_authority") == "native-manual-v1"
    assert settings == prior
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            assert get(ws) == after
            for wait in (0, 0.1, 60, 599.75, 600):
                save(ws, {"max_wait_seconds": wait})
        host.shutdown()
    assert not provider.calls


def test_invalid_policy_and_failed_write_never_replace_the_durable_selection(tmp_path, provider):
    path = config_file(tmp_path)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            current = save(ws, {"enabled": True, "fallback_routes": [BACKUP]})
            before = path.read_bytes()
            no_id = command(ws, "get", None)
            assert no_id["error"]["code"] == "invalid_routing_setting"
            for bad in [
                None, [], {"api_key": HIDDEN}, {"enabled": "true"}, {"max_attempts": True},
                {"max_attempts": 0}, {"max_attempts": 13}, {"max_attempts": 1.5},
                {"max_wait_seconds": False}, {"max_wait_seconds": -1}, {"max_wait_seconds": 601},
                {"fallback_routes": [BACKUP] * 5}, {"auxiliary_routes": {"unknown": []}},
                {"auxiliary_routes": {"vision": [dict(BACKUP, api_key=HIDDEN)]}},
                {"fallback_routes": [dict(BACKUP, provider="missing-provider")]},
                {"fallback_routes": [dict(BACKUP, model="sk-" + HIDDEN)]},
                {"fallback_routes": [dict(BACKUP, reasoning_effort="max")]},
                {"fallback_routes": [dict(BACKUP, reasoning_enabled=True)]},
                {"fallback_routes": [dict(BACKUP, reasoning_effort="high", reasoning_enabled=True)]},
                {"fallback_routes": [{"mode": "local", "model": "a.gguf", "reasoning_enabled": False}]},
                {"fallback_routes": [dict(BACKUP, mode="local")]},
            ]:
                reply = command(ws, "set", "invalid", config=bad, expected_revision=current["revision"])
                assert reply["ok"] is False and reply["error"]["code"] == "invalid_routing_setting"
            assert get(ws) == current and path.read_bytes() == before
            path.write_bytes(HIDDEN.encode())
            failed = command(ws, "set", "no-commit", expected_revision=current["revision"], config={})
            assert failed["error"]["code"] == "routing_setting_failed"
            assert path.read_bytes() == HIDDEN.encode()
            path.write_bytes(before)
            assert get(ws) == current
        host.shutdown()
    assert not provider.calls


@pytest.fixture
def wire(tmp_path, provider):
    state = SimpleNamespace(models=[], status=429, wait=30, hold=False, pending=Event(), resume=Event())

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            model = payload["model"]
            state.models.append(model)
            if state.hold:
                state.pending.set()
                state.resume.wait(12)
            status = state.status if model == "test-A" else 200
            if status == "tool" and payload["messages"][-1]["role"] != "user":
                status = 429
            if isinstance(status, int) and status != 200:
                self.send_response(status)
                self.send_header("Retry-After", str(state.wait))
                self.end_headers()
                self.wfile.write(json.dumps({"error": {"message": HIDDEN}}).encode())
                return
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()

            def emit(delta, reason):
                event = {"choices": [{"index": 0, "delta": delta, "finish_reason": reason}]}
                self.wfile.write(f"data: {json.dumps(event)}\n\n".encode())

            if status in {"stream_error", "partial_error", "activity_error"}:
                if status == "partial_error":
                    emit({"content": "partial"}, None)
                if status == "activity_error":
                    emit({"tool_calls": [{"index": 0, "type": "function", "id": "once",
                                          "function": {"name": "ipython", "arguments": "{"}}]}, None)
                failure = {"error": {"type": "rate_limit_error", "message": HIDDEN,
                                     "metadata": {"retry_after_seconds": "12.5", "provider": HIDDEN}}}
                self.wfile.write(f"data: {json.dumps(failure)}\n\n".encode())
                return
            if status == "tool":
                call = {"category": "explore", "code": "print('once')"}
                emit({"role": "assistant", "tool_calls": [{"index": 0, "type": "function",
                      "id": "once", "function": {"name": "ipython", "arguments": json.dumps(call)}}]}, None)
                emit({}, "tool_calls")
            else:
                emit({"role": "assistant", "content": "answer-" + model}, None)
                if status == "partial":
                    return
                emit({}, "stop")
            self.wfile.write(b"data: [DONE]\n\n")

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = Thread(target=server.serve_forever, kwargs={"poll_interval": .05}, daemon=True)
    thread.start()
    path = config_file(tmp_path)
    config = json.loads(path.read_bytes())
    config["cloud"]["custom_endpoints"][0]["base_url"] = f"http://127.0.0.1:{server.server_port}/v1"
    path.write_text(json.dumps(config))
    try:
        yield state
    finally:
        state.resume.set()
        server.shutdown()
        server.server_close()
        thread.join(2)


def failure(ws, sid, ticket):
    submit(ws, sid, ticket, "test rejection")
    return settle(ws, sid, ticket)


def settle(ws, sid, ticket):
    start = frame(ws, "start", session_id=sid, ticket_id=ticket)
    events = []
    deadline = time.monotonic() + 20
    while True:
        event = json.loads(ws.recv(timeout=max(.1, deadline - time.monotonic())))
        assert HIDDEN not in json.dumps(event)
        if event["type"] == "run:settled" and event["run_id"] == start["run_id"]:
            break
        events.append(event)
    assert any(e["type"] == "done" and e["status"] == "error" for e in events)
    return events


def offers(events):
    return [e for e in events if e["type"] == "provider-recovery:offer"]


@pytest.mark.parametrize("status", ["stream_error", "partial_error", "activity_error"])
def test_stream_error_is_manual_only_before_output(tmp_path, wire, status):
    wire.status = status
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            save(ws, {"enabled": True, "max_attempts": 2, "max_wait_seconds": 0,
                      "fallback_routes": [BACKUP]})
            events = failure(ws, sid, "stream-failed")
            if status == "stream_error":
                offer, = offers(events)
                assert offer["status_code"] == 429 and offer["reason"] == "rate_limit"
                assert offer["cooldown_seconds"] == 13 and offer["confirmation_required"]
            else:
                assert not offers(events)
            assert not offers(failure(ws, sid, "cooldown"))
            assert wire.models == ["test-A"]
        host.shutdown()


def test_configured_manual_choice_never_changes_the_pinned_chat_or_retries(tmp_path, wire):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            plan = save(ws, {"enabled": True, "max_attempts": 2, "max_wait_seconds": 0,
                             "fallback_routes": [PRIMARY, BACKUP, dict(PRIMARY, model="unknown"),
                                                 {"mode": "local", "model": "unconfigured.gguf"}]})
            wire.wait = 10**9
            events = failure(ws, sid, "reject")
            offer, = offers(events)
            request, = [e for e in events if e["type"] == "model:request_manifest" and e["outcome"] == "failed"]
            done, = [e for e in events if e["type"] == "done"]
            assert events.index(request) < events.index(offer) < events.index(done)
            assert offer["session_id"] == sid and offer["manifest_id"] == request["manifest_id"]
            assert offer["run_id"] == request["run"]["run_id"] and offer["revision"] == plan["revision"]
            assert offer["eligible"] == [BACKUP] and len(offer["unavailable"]) == 3
            assert offer["reason"] == "rate_limit" and 0 < offer["cooldown_seconds"] <= 14400
            assert offer["confirmation_required"] and not offer["automatic"]
            assert wire.models == ["test-A"]
            blocked = failure(ws, sid, "cooldown")
            assert not any(e["type"] == "model:request_manifest" for e in blocked)
            assert "cooling down" in next(e for e in blocked if e["type"] == "done")["text"]
            assert wire.models == ["test-A"]
            ws.send(json.dumps({"type": "model:options", "id": sid, "request_id": "still"}))
            assert frame(ws, "model:options", request_id="still")["current"]["model"] == "test-A"
            ws.send(json.dumps(dict(BACKUP, type="mode:set", scope="session", id=sid, request_id="change")))
            frame(ws, "session:settings:ack", request_id="change", status="applied", session_id=sid)
            assert wire.models == ["test-A"]
            submit(ws, sid, "manual", "retry after user choice")
            assert finish(ws, sid, "manual") == "answer-test-B"
            assert wire.models == ["test-A", "test-B"]
            ws.send('{"type":"model:request_manifests"}')
            rows = frame(ws, "model:request_manifests")["items"]
            assert [item["route"]["model"] for item in rows] == wire.models
            assert len({item["manifest_id"] for item in rows}) == 2
        host.shutdown()


def test_detached_failure_offer_follows_its_manifest_across_a_passive_policy_read(tmp_path, wire):
    from tests.test_rust_host_windows import moved, open_window, pinned

    wire.hold = True
    with running(tmp_path, mode="native") as host, host.ws() as main:
        sid = native_session(main)
        plan = save(main, {"enabled": True, "fallback_routes": [BACKUP]})
        with host.ws(pinned(sid, view_handoff=1)) as child:
            moved(main, child, sid, open_window(child, sid))
            submit(child, sid, "failed", "hold one request")
            try:
                assert wire.pending.wait(5)
                assert get(main) == plan
            finally:
                wire.resume.set()
            events = settle(child, sid, "failed")
            manifest, = [e for e in events if e["type"] == "model:request_manifest" and e["outcome"] == "failed"]
            offer, = offers(events)
            done, = [e for e in events if e["type"] == "done"]
            assert events.index(manifest) < events.index(offer) < events.index(done)
            assert offer["run_id"] == manifest["run"]["run_id"]
            assert offer["session_id"] == manifest["run"]["session_id"] == sid
            assert offer["manifest_id"] == manifest["manifest_id"]
            assert offer["revision"] == plan["revision"] and offer["eligible"] == [BACKUP]
            assert offer["confirmation_required"] and not offer["automatic"]
            assert wire.models == ["test-A"]


@pytest.mark.parametrize("restore", [False, True])
def test_disabling_policy_inside_an_active_request_prevents_stale_offers(tmp_path, wire, restore):
    wire.hold = True
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as settings:
            sid = native_session(ws)
            native_session(settings)
            plan = save(ws, {"enabled": True, "fallback_routes": [BACKUP]})
            submit(ws, sid, "block", "hold for policy change")
            assert wire.pending.wait(5)
            disabled = save(settings, {}, plan["revision"])
            if restore:
                restored = save(settings, plan["config"], disabled["revision"])
                assert restored == plan
            wire.resume.set()
            assert offers(settle(ws, sid, "block")) == []
            wire.status = 200
            submit(ws, sid, "primary", "test pinned")
            assert finish(ws, sid, "primary") == "answer-test-A"
            assert wire.models == ["test-A", "test-A"]
        host.shutdown()


def test_expiry_is_passive_and_keeps_the_original_provider(tmp_path, wire):
    wire.wait = 1
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            save(ws, {"enabled": True, "fallback_routes": [BACKUP]})
            offer, = offers(failure(ws, sid, "limited"))
            assert offer["cooldown_seconds"] == 1
            wire.status = 200
            time.sleep(1.05)
            assert wire.models == ["test-A"]
            submit(ws, sid, "user-choice", "try the pinned route again")
            assert finish(ws, sid, "user-choice") == "answer-test-A"
            assert wire.models == ["test-A", "test-A"]
        host.shutdown()


def test_replaced_catalog_rejects_an_inflight_throttle_and_previous_alternatives(tmp_path, wire):
    wire.hold = True
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as settings:
            sid = native_session(ws)
            native_session(settings)
            save(ws, {"enabled": True, "fallback_routes": [BACKUP]})
            submit(ws, sid, "old", "hold until the catalog changes")
            assert wire.pending.wait(5)
            row = json.loads(config_file(tmp_path).read_bytes())["cloud"]["custom_endpoints"][0]
            row["models"] = ["test-A"]
            settings.send(json.dumps({"type": "cloud:custom-endpoint:save", "request_id": "change",
                                      "endpoint": row}))
            frame(settings, "cloud:custom-endpoint:saved", request_id="change")
            wire.resume.set()
            assert offers(settle(ws, sid, "old")) == []
            wire.status = 401
            offer, = offers(failure(ws, sid, "updated"))
            assert not offer["eligible"] and offer["unavailable"][0]["reason"] == "unavailable"
            assert wire.models == ["test-A", "test-A"]
        host.shutdown()


def test_no_alternate_on_partial_effect_ambiguous_status_or_exhausted_budget(tmp_path, wire):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            save(ws, {"enabled": True, "max_attempts": 1, "fallback_routes": [BACKUP]})
            wire.status = 404
            offer, = offers(failure(ws, sid, "exhausted"))
            assert offer["remaining_attempts"] == 0 and not offer["eligible"]
            save(ws, {"enabled": True, "max_attempts": 4, "fallback_routes": [BACKUP]})
            for status in (403, 503, 400, "partial", "tool"):
                wire.status = status
                events = failure(ws, sid, str(status))
                assert not offers(events)
                if status == "partial":
                    assert any(e["type"] == "token" for e in events)
                if status == "tool":
                    assert any(e.get("event") == "tool:result" for e in events)
            assert wire.models == ["test-A"] * 7
        host.shutdown()


def test_native_confirmation_only_does_not_enable_automatic_python_dispatch(tmp_path, provider):
    from llm_router import LLMRouter
    from llm_router_config import load_llm_config

    path = config_file(tmp_path)

    def reopen():
        return LLMRouter(load_llm_config(str(path)), str(tmp_path), str(path), str(tmp_path))

    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            saved = save(ws, {"enabled": True, "fallback_routes": [BACKUP]})
        host.shutdown()
    before = path.read_bytes()
    reverted = reopen()
    inactive = reference.snapshot(reverted)
    assert inactive["activation"] == "manual" and not inactive["config"]["enabled"]
    assert inactive["config"]["fallback_routes"] == [BACKUP]
    assert path.read_bytes() == before
    reviewed = reference.save(reverted, {"expected_revision": inactive["revision"], "config": saved["config"]})
    assert reviewed["activation"] == "automatic" and reference.snapshot(reopen()) == reviewed
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            previous = get(ws)
            assert previous == saved
            assert save(ws, previous["config"], previous["revision"]) == saved
        host.shutdown()
    restored = reference.snapshot(reopen())
    assert restored["activation"] == "manual" and not restored["config"]["enabled"]
    assert restored["config"] == inactive["config"]
    assert not provider.calls

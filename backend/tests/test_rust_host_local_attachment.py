"""Explicit attachment to a disposable, user-managed local model listener."""

from contextlib import suppress
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import re
import secrets
import socket
from threading import Event, Thread
import time

import pytest

from model_runtime.context import LocalAttachmentUnavailable, session_model_route
from model_runtime.runtime_catalog import configure_runtime, set_selected_runtime
from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit
from tests.test_rust_host_budget import options
from tests.support.conversation_sessions import open_sessions
from tests.test_rust_host_local import configure as configure_gguf, select, simulator
from tests.test_rust_host_local_routing import new_chat
from tests.test_rust_host_windows import moved, open_window, pinned

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")
MODEL = "team/model-id"
ROUTE = {"mode": "local", "provider": "local", "model": MODEL}
PRIVATE = "fixture-private-local-message"
ANSWER = "Local answer Ω"


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def respond(self, status, mime, body):
        self.send_response(status)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
        self.wfile.flush()

    def record(self):
        server = self.server
        server.requests.append((self.command, self.path))
        if any(key in self.headers for key in ("Authorization", "Proxy-Authorization", "Cookie", "X-Api-Key")):
            server.sent_credentials = True

    def do_GET(self):
        self.record()
        if self.path != "/v1/models":
            return self.respond(404, "text/plain", b"")
        self.server.listing.set()
        if not self.server.allow_listing.wait(10):
            return
        rows = [{"id": name, "object": "model"} for name in self.server.models]
        with suppress(BrokenPipeError, ConnectionResetError):
            self.respond(200, "application/json", json.dumps({"object": "list", "data": rows}).encode())

    def do_POST(self):
        self.record()
        if self.path != "/v1/chat/completions":
            return self.respond(404, "text/plain", b"")
        length = int(self.headers.get("Content-Length", "0"))
        if not 0 < length <= 2_000_000:
            return self.respond(400, "text/plain", b"")
        self.server.posts.append(json.loads(self.rfile.read(length)))
        self.server.received.set()
        if not self.server.release.wait(12):
            return self.respond(408, "text/plain", b"")
        events = [
            {"choices": [{"index": 0, "delta": {"role": "assistant", "content": ANSWER}, "finish_reason": None}]},
            {"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]},
            {"choices": [], "usage": {"prompt_tokens": 22, "completion_tokens": 3, "total_tokens": 25}},
        ]
        stream = "".join(f"data: {json.dumps(row)}\n\n" for row in events) + "data: [DONE]\n\n"
        self.respond(200, "text/event-stream", stream.encode())


class Listener(ThreadingHTTPServer):
    allow_reuse_address = True

    def __init__(self, port=0):
        super().__init__(("127.0.0.1", port), Handler)
        self.origin = f"http://127.0.0.1:{self.server_port}"
        self.listing = Event()
        self.allow_listing = Event()
        self.allow_listing.set()
        self.models = ["other/model-id", MODEL]
        self.sockets = []
        self.requests = []
        self.posts = []
        self.sent_credentials = False
        self.received = Event()
        self.release = Event()
        self.release.set()
        self.thread = Thread(target=self.serve_forever, kwargs={"poll_interval": 0.02}, daemon=True)
        self.thread.start()

    def get_request(self):
        connection, address = super().get_request()
        self.sockets.append(connection)
        return connection, address

    def stop(self):
        self.allow_listing.set()
        self.release.set()
        if self.thread.is_alive():
            self.shutdown()
            self.thread.join(3)
        self.server_close()
        for connection in self.sockets:
            with suppress(OSError):
                connection.shutdown(socket.SHUT_RDWR)
            connection.close()

    def __exit__(self, *args):
        self.stop()

    def idle(self):
        assert not self.sockets and not self.requests and not self.posts


def configure(root, listener, runtime="mlx", *, suffix=False, supported=True, model=MODEL):
    path = root / "config/llm_config.json"
    config = json.loads(path.read_bytes())
    config.update(mode="local", local={}, inference={})
    set_selected_runtime(config, runtime)
    endpoint = listener.origin + "/v1"
    row = configure_runtime(config, runtime, {
        "endpoint": endpoint, "model": model, "context_size": 8192, "api_key_env": "",
    })
    assert row["endpoint"] == listener.origin
    if suffix:
        config["inference"]["runtimes"][runtime]["endpoint"] = endpoint
    if supported:
        config["action_surface"]["support_matrix"].append({
            "profile": "trusted-local.v1", "provider": "local", "model": model,
            "adapter": runtime + ".openai_chat_completions", "status": "developer",
        })
    path.write_text(json.dumps(config))
    return path


def ask(ws, chat, operation="get", *, ok=True, **fields):
    request = secrets.token_hex(8)
    ws.send(json.dumps({"type": "inference:attachment:" + operation,
                        "request_id": request, "chat_id": chat, **fields}))
    reply = frame(ws, "inference:attachment", request_id=request)
    assert reply["chat_id"] == chat and reply["operation"] == operation
    assert reply["ok"] is ok, reply
    if not ok:
        assert reply["retryable"] is False and re.fullmatch(r"[a-z0-9_]+", reply["error"])
        assert "review" not in reply and PRIVATE not in json.dumps(reply)
    else:
        assert type(reply["attached"]) is bool and type(reply["available"]) is bool
        assert ("review" in reply) == (operation == "get" and reply["available"])
    return reply


def review(ws, chat, listener, runtime="mlx", *, attached=False, route=None):
    result = ask(ws, chat)
    assert result["available"] and result["attached"] is attached
    assert result["route"] == route
    row = result["review"]
    assert re.fullmatch(r"[a-f0-9]{48}", row["review_id"])
    assert row == {
        "schema": "variant1.local-attachment.v1", "review_id": row["review_id"],
        "runtime_id": runtime, "endpoint": listener.origin + "/v1", "model": MODEL,
        "context_size": 8192, "expires_in_ms": 30_000,
    }
    return row


def confirm(ws, chat, operation, row, *, ok=True, confirmed=True, **extra):
    result = ask(ws, chat, operation, ok=ok, confirmed=confirmed, review=row, **extra)
    if ok:
        assert result["attached"] is (operation == "connect")
        assert result["route"] == ROUTE
    return result


def local_turn(ws, chat, ticket):
    submit(ws, chat, ticket, PRIVATE + " " + ticket)
    assert finish(ws, chat, ticket) == ANSWER


def blocked_turn(ws, chat, ticket, *, socket_lost=False):
    submit(ws, chat, ticket, PRIVATE + " " + ticket)
    deadline = time.monotonic() + 12
    while time.monotonic() < deadline:
        row = json.loads(ws.recv(timeout=max(0.1, deadline - time.monotonic())))
        if row.get("ticket_id") != ticket or row["type"] not in ("chat:rejected", "start"):
            continue
        assert row["session_id"] == chat
        if row["type"] == "chat:rejected":
            assert row["error"] == "local_attachment_required"
            return
        assert socket_lost, row
        done = frame(ws, "done", run_id=row["run_id"], status="error", durable=True)
        assert done["receipt"]["provider_attempts"] <= 1
        frame(ws, "run:settled", run_id=row["run_id"], status="error")
        return
    pytest.fail("Local turn was neither rejected nor settled")


@pytest.mark.parametrize("runtime", ["mlx", "vllm", "sglang", "openai_compatible"])
def test_reviewed_connection_is_reused_and_disconnect_requires_fresh_consent(tmp_path, provider, runtime):
    with Listener() as local:
        config = configure(tmp_path, local, runtime, suffix=runtime == "openai_compatible")
        original = config.read_bytes()
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            chat = native_session(ws)
            assert options(ws, chat)["current"] is None
            first = review(ws, chat, local, runtime)
            local.idle()
            confirm(ws, chat, "connect", first)
            assert local.requests == [("GET", "/v1/models")]
            assert options(ws, chat)["current"] == ROUTE
            for ticket in ("one", "two"):
                local_turn(ws, chat, ticket)
            assert len(local.sockets) == 1
            assert local.requests == [("GET", "/v1/models")] + [("POST", "/v1/chat/completions")] * 2
            assert len(local.posts) == 2 and not local.sent_credentials
            for ticket, payload in zip(("one", "two"), local.posts):
                assert payload["model"] == MODEL and payload["stream"] is True
                assert payload["messages"][-1]["content"].startswith(PRIVATE + " " + ticket)
                assert payload["tools"][0]["function"]["name"] == "ipython"
                assert {"reasoning_budget", "chat_template_kwargs", "cache_prompt"}.isdisjoint(payload)
            assert any(row.get("content") == ANSWER for row in local.posts[1]["messages"])
            disconnect = review(ws, chat, local, runtime, attached=True, route=ROUTE)
            confirm(ws, chat, "disconnect", disconnect)
            assert options(ws, chat)["current"] == ROUTE
            blocked_turn(ws, chat, "offline")
            confirm(ws, chat, "connect", first, ok=False)
            confirm(ws, chat, "disconnect", disconnect, ok=False)
            fresh = review(ws, chat, local, runtime, route=ROUTE)
            assert fresh["review_id"] not in (first["review_id"], disconnect["review_id"])
            assert len(local.sockets) == 1 and len(local.requests) == 3
            confirm(ws, chat, "connect", fresh)
            local_turn(ws, chat, "after-reconnect")
            assert len(local.sockets) == 2
            assert local.requests[3:] == [("GET", "/v1/models"), ("POST", "/v1/chat/completions")]
            assert PRIVATE + " offline" not in json.dumps(local.posts)
            assert not provider.calls and config.read_bytes() == original


def test_unqualified_local_runtime_has_no_review_and_never_probes(tmp_path, provider):
    with Listener() as local:
        configure(tmp_path, local, supported=False)
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            chat = native_session(ws)
            state = ask(ws, chat)
            assert not state["available"] and not state["attached"]
            assert "review" not in state and state["route"] is None
            assert options(ws, chat)["current"] is None
            submit(ws, chat, "unqualified", PRIVATE)
            frame(ws, "chat:rejected", ticket_id="unqualified", error="model_selection_required")
        local.idle()
        assert not provider.calls


def test_dialog_requires_viewed_chat_exact_review_and_explicit_confirmation(tmp_path, provider):
    with Listener() as local:
        configure(tmp_path, local)
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            chat = native_session(ws)
            old = review(ws, chat, local)
            current = review(ws, chat, local)
            assert current["review_id"] != old["review_id"]
            confirm(ws, chat, "connect", old, ok=False)
            for confirmed in (False, 1, "true"):
                row = review(ws, chat, local)
                confirm(ws, chat, "connect", row, confirmed=confirmed, ok=False)
            row = review(ws, chat, local)
            ask(ws, chat, "connect", ok=False, review=row)
            confirm(ws, chat, "connect", review(ws, chat, local), ok=False, alias=PRIVATE)
            confirm(ws, chat, "disconnect", review(ws, chat, local), ok=False)
            for changed in (
                {"model": "model-id"}, {"runtime_id": "vllm"}, {"context_size": 4096},
                {"endpoint": local.origin}, {"expires_in_ms": 60000}, {"extra": PRIVATE},
            ):
                row = review(ws, chat, local)
                confirm(ws, chat, "connect", {**row, **changed}, ok=False)
            row = review(ws, chat, local)
            with host.ws(f"&view_role=detached_chat&view_chat_id={chat}") as detached:
                frame(detached, "hello")
                ask(detached, chat, ok=False)
                confirm(detached, chat, "connect", row, ok=False)
            sibling = new_chat(ws, "sibling")
            assert sibling != chat
            ask(ws, chat, ok=False)
            confirm(ws, chat, "connect", row, ok=False)
            confirm(ws, sibling, "connect", row, ok=False)
            assert options(ws, chat)["current"] is None
            assert options(ws, sibling)["current"] is None
        local.idle()
        assert not provider.calls


def test_main_peers_cannot_share_a_review_connection_or_disconnect(tmp_path, provider):
    with Listener() as local:
        configure(tmp_path, local)
        with running(tmp_path, mode="native") as host, host.ws() as owner, host.ws() as other:
            chat = native_session(owner)
            assert native_session(other) == chat
            connect = review(owner, chat, local)
            confirm(other, chat, "connect", connect, ok=False)
            pending = review(other, chat, local)
            assert pending["review_id"] != connect["review_id"]
            local.idle()
            confirm(owner, chat, "connect", connect)
            ask(other, chat, ok=False)
            blocked_turn(other, chat, "not-owner")
            disconnect = review(owner, chat, local, attached=True, route=ROUTE)
            confirm(other, chat, "disconnect", disconnect, ok=False)
            assert local.requests == [("GET", "/v1/models")]
            confirm(owner, chat, "disconnect", disconnect)
            confirm(other, chat, "connect", pending, ok=False)
            assert len(local.sockets) == 1 and not local.posts and not provider.calls


def test_listener_must_advertise_the_exact_qualified_model(tmp_path, provider):
    with Listener() as local:
        local.models = ["model-id", "other/model-id", MODEL + "-v2"]
        configure(tmp_path, local)
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            chat = native_session(ws)
            connect = review(ws, chat, local)
            confirm(ws, chat, "connect", connect, ok=False)
            assert options(ws, chat)["current"] is None
            confirm(ws, chat, "connect", connect, ok=False)
            assert local.requests == [("GET", "/v1/models")]
            assert len(local.sockets) == 1 and not local.sent_credentials and not provider.calls


def test_changed_settings_invalidate_the_endpoint_before_any_listing(tmp_path, provider):
    with Listener() as original, Listener() as replacement:
        path = configure(tmp_path, original)
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            chat = native_session(ws)
            pending = review(ws, chat, original)
            config = json.loads(path.read_bytes())
            config["inference"]["runtimes"]["mlx"]["endpoint"] = replacement.origin
            path.write_text(json.dumps(config))
            confirm(ws, chat, "connect", pending, ok=False)
        original.idle()
        replacement.idle()
        assert not provider.calls


def test_active_local_turn_rejects_queued_and_steered_input(tmp_path, provider):
    with Listener() as local:
        configure(tmp_path, local)
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            chat = native_session(ws)
            confirm(ws, chat, "connect", review(ws, chat, local))
            local.release.clear()
            try:
                submit(ws, chat, "root", PRIVATE + " approved")
                start = frame(ws, "start", session_id=chat, ticket_id="root")
                assert local.received.wait(5)
                for delivery in ("follow_up", "steer"):
                    ws.send(json.dumps({
                        "type": "chat", "session_id": chat, "client_id": "client", "delivery": delivery,
                        "run_id": start["run_id"], "admission_id": start["admission_id"],
                        "ticket_id": delivery, "request_id": delivery, "text": "forbidden-input-" + delivery,
                    }))
                    frame(ws, "chat:queue_rejected", session_id=chat, ticket_id=delivery,
                          accepted=False, error="local_attachment_requires_idle")
            finally:
                local.release.set()
            done = frame(ws, "done", run_id=start["run_id"], status="ok", durable=True)
            assert done["text"] == ANSWER and done["receipt"]["llm_calls"] == 1
            frame(ws, "run:settled", run_id=start["run_id"])
            assert options(ws, chat)["current"] == ROUTE
            local_turn(ws, chat, "next")
            assert len(local.sockets) == 1 and len(local.posts) == 2
            assert "forbidden-input-" not in json.dumps(local.posts)
            ws.send(json.dumps({"type": "chat:session:get", "id": chat}))
            assert "forbidden-input-" not in json.dumps(frame(ws, "chat:session")["session"])
            assert not provider.calls


def test_replacement_listener_never_receives_a_reconnect_probe_or_chat(tmp_path, provider):
    with Listener() as original:
        configure(tmp_path, original)
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            chat = native_session(ws)
            connect = review(ws, chat, original)
            confirm(ws, chat, "connect", connect)
            local_turn(ws, chat, "approved")
            assert original.requests == [("GET", "/v1/models"), ("POST", "/v1/chat/completions")]
            assert len(original.sockets) == 1
            port = original.server_port
            original.stop()
            with Listener(port) as replacement:
                blocked_turn(ws, chat, "lost", socket_lost=True)
                assert options(ws, chat)["current"] == ROUTE
                confirm(ws, chat, "connect", connect, ok=False)
                blocked_turn(ws, chat, "still-offline")
            replacement.idle()
            assert not provider.calls


def test_restart_keeps_the_route_but_no_socket_or_pending_confirmation(tmp_path, provider):
    with Listener() as local:
        configure(tmp_path, local)
        with running(tmp_path, mode="native") as host:
            with host.ws() as ws:
                chat = native_session(ws)
                confirm(ws, chat, "connect", review(ws, chat, local))
                local_turn(ws, chat, "first")
                pending = review(ws, chat, local, attached=True, route=ROUTE)
            host.shutdown()
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            assert native_session(ws) == chat
            assert options(ws, chat)["current"] == ROUTE
            blocked_turn(ws, chat, "before-review")
            confirm(ws, chat, "connect", pending, ok=False)
            again = review(ws, chat, local, route=ROUTE)
            assert again["review_id"] != pending["review_id"]
            assert len(local.sockets) == 1 and len(local.requests) == 2
            confirm(ws, chat, "connect", again)
            local_turn(ws, chat, "second")
            assert len(local.sockets) == 2
            assert local.requests == [("GET", "/v1/models"), ("POST", "/v1/chat/completions")] * 2
            assert "before-review" not in json.dumps(local.posts)
            assert not local.sent_credentials and not provider.calls


def test_successful_window_transfer_retires_both_pending_and_attached_authority(tmp_path, provider):
    with Listener() as local:
        configure(tmp_path, local)
        with running(tmp_path, mode="native") as host, host.ws() as main:
            chat = native_session(main)
            for attached in (False, True):
                if attached:
                    confirm(main, chat, "connect", review(main, chat, local))
                offer = review(main, chat, local, attached=attached, route=ROUTE if attached else None)
                with host.ws(pinned(chat, view_handoff=1)) as window:
                    key = open_window(window, chat)
                    moved(main, window, chat, key)
                    ask(window, chat, ok=False)
                    if attached:
                        blocked_turn(window, chat, "after-transfer")
                    moved(window, main, chat, key, "return", "back")
                confirm(main, chat, "disconnect" if attached else "connect", offer, ok=False)
                if attached:
                    blocked_turn(main, chat, "after-return")
                    review(main, chat, local, route=ROUTE)
                else:
                    local.idle()
            assert local.requests == [("GET", "/v1/models")]
            assert not provider.calls


def test_navigation_while_a_listing_is_pending_cannot_commit_the_route(tmp_path, provider):
    with Listener() as local:
        configure(tmp_path, local)
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            chat = native_session(ws)
            offer = review(ws, chat, local)
            local.allow_listing.clear()
            ws.send(json.dumps({"type": "inference:attachment:connect", "chat_id": chat,
                                "request_id": "slow", "confirmed": True, "review": offer}))
            try:
                assert local.listing.wait(5)
                sibling = new_chat(ws, "change-during-connection")
                assert sibling != chat
                assert_cancelled(local)
                assert options(ws, chat)["current"] is None
            finally:
                local.allow_listing.set()
            assert options(ws, sibling)["current"] is None
            assert options(ws, chat)["current"] is None
            assert local.requests == [("GET", "/v1/models")]
            assert not provider.calls


@pytest.mark.parametrize("check", ["turn", "status", "disconnect"])
def test_changed_endpoint_retires_a_selected_socket_even_if_settings_are_restored(tmp_path, provider, check):
    with Listener() as first, Listener() as second:
        path = configure(tmp_path, first)
        saved = path.read_bytes()
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            chat = native_session(ws)
            confirm(ws, chat, "connect", review(ws, chat, first))
            pending = review(ws, chat, first, attached=True, route=ROUTE)
            altered = json.loads(saved)
            altered["inference"]["runtimes"]["mlx"]["endpoint"] = second.origin
            path.write_text(json.dumps(altered))
            if check == "turn":
                blocked_turn(ws, chat, "changed")
            elif check == "status":
                ask(ws, chat, ok=False)
            else:
                confirm(ws, chat, "disconnect", pending, ok=False)
            path.write_bytes(saved)
            blocked_turn(ws, chat, "restored")
            assert first.requests == [("GET", "/v1/models")]
            second.idle()
            fresh = review(ws, chat, first, route=ROUTE)
            confirm(ws, chat, "connect", fresh)
            local_turn(ws, chat, "confirmed")
            assert len(first.sockets) == 2 and len(first.posts) == 1
            assert "restored" not in json.dumps(first.posts)
            assert not provider.calls


def assert_cancelled(listener):
    """The server is still holding its response. Only the client can close this socket."""
    assert len(listener.sockets) == 1
    connection = listener.sockets[0]
    connection.settimeout(2)
    with suppress(ConnectionResetError):
        assert connection.recv(1) == b""


def test_owner_disconnect_cancels_a_live_listing_without_waiting_for_the_response(tmp_path, provider):
    with Listener() as local:
        configure(tmp_path, local)
        with running(tmp_path, mode="native") as host:
            try:
                with host.ws() as ws:
                    chat = native_session(ws)
                    offer = review(ws, chat, local)
                    local.allow_listing.clear()
                    ws.send(json.dumps({"type": "inference:attachment:connect", "chat_id": chat,
                                        "request_id": "slow", "confirmed": True, "review": offer}))
                    assert local.listing.wait(5)
                assert_cancelled(local)
            finally:
                local.allow_listing.set()
            with host.ws() as another:
                assert native_session(another) == chat
                assert options(another, chat)["current"] is None
                confirm(another, chat, "connect", offer, ok=False)
            assert local.requests == [("GET", "/v1/models")] and not provider.calls


def test_a_fresh_picker_choice_can_replace_a_reviewed_server(tmp_path, provider):
    with Listener() as local:
        configure(tmp_path, local)
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            chat = native_session(ws)
            confirm(ws, chat, "connect", review(ws, chat, local))
            disconnect = review(ws, chat, local, attached=True, route=ROUTE)
            ws.send(json.dumps({"type": "mode:set", "scope": "session", "id": chat, "mode": "cloud",
                                "provider": "custom-fixture", "model": "test-B", "request_id": "pick"}))
            ack = frame(ws, "session:settings:ack", request_id="pick", session_id=chat)
            assert ack["status"] == "applied", ack
            assert not provider.calls
            confirm(ws, chat, "disconnect", disconnect, ok=False)
            submit(ws, chat, "new-topic", "new destination")
            assert finish(ws, chat, "new-topic") == "Answer from test-B"
            assert len(provider.calls) == 1 and local.requests == [("GET", "/v1/models")]


def test_a_saved_listener_never_becomes_a_gguf_choice_on_upgrade_or_rollback(tmp_path, simulator):
    directory, models, config = configure_gguf(tmp_path, simulator)
    gguf = json.loads(config.read_bytes())
    gguf["local"]["prewarm"] = False
    name = "first.gguf"
    with Listener() as local:
        local.models = [name]
        configure(tmp_path, local, model=name)
        with running(tmp_path, mode="native") as host:
            with host.ws() as ws:
                chat = native_session(ws)
                offer = ask(ws, chat)["review"]
                assert offer["model"] == name
                result = ask(ws, chat, "connect", confirmed=True, review=offer)
                assert result["attached"] and result["route"]["model"] == name
            host.shutdown()
        config.write_text(json.dumps(gguf))
        sessions = open_sessions(tmp_path / "data/conversations")
        state = sessions.get_session(chat)["model_route"]
        assert state["_local_attachment_v1"] and state["model"] == name
        assert local.origin not in json.dumps(state)
        with pytest.raises(LocalAttachmentUnavailable):
            session_model_route(sessions, chat, None)
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            assert native_session(ws) == chat
            assert options(ws, chat)["current"]["model"] == name
            blocked_turn(ws, chat, "unconfirmed")
            ws.send(json.dumps({"type": "automation:add", "name": "Demo", "prompt": "scheduled",
                                "trigger": {"type": "interval", "seconds": 3600},
                                "request_id": "add", "create_request_id": "create"}))
            row = frame(ws, "automation:error", request_id="add")
            assert row["error"] == "automation_model_route_unavailable"
            assert not (directory / "starts").exists()
            select(ws, chat, models["first"], "choose", True)
            assert options(ws, chat)["current"]["model"] == models["first"]
            assert local.requests == [("GET", "/v1/models")]

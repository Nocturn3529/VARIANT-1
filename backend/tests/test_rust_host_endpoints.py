"""Exercise native endpoint transactions using isolated settings and loopback-only calls."""

import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Event, Thread
from types import SimpleNamespace

import pytest

from file_lock import locked_file
from model_providers.custom_endpoints import normalize_endpoint
from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit
from tests.test_rust_host_credentials import FIRST, SECOND, command, options, safe, selected


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")


def send(ws, action, rid, *, blocked=False, **fields):
    prefix = "cloud:custom-endpoint:"
    wire = "cloud:custom-endpoints:list" if action == "list" else prefix + action
    ws.send(json.dumps({"type": wire, "request_id": rid, **fields}))
    if blocked:
        reply = safe(frame(ws, prefix + "error", operation=action, request_id=rid))
        assert reply["error"]
        return reply
    if action == "list":
        return safe(frame(ws, "cloud:custom-endpoints", request_id=rid))["items"]
    kind = {"validate": "validated", "save": "saved", "activate": "activated", "remove": "removed"}[action]
    reply = safe(frame(ws, prefix + kind, operation=action, request_id=rid))
    if action != "validate":
        safe(frame(ws, "config"))
    return reply


def configure(root, provider):
    path = root / "config/llm_config.json"
    settings = json.loads(path.read_bytes())
    settings["action_surface"]["support_matrix"].append({
        "profile": "trusted-local.v1", "provider": "custom-studio-rack*", "adapter": "openai.*",
        "model": "rack-*", "status": "developer",
    })
    path.write_text(json.dumps(settings))
    row = {"name": "Studio Rack", "base_url": provider.origin + "/v1/", "model": "rack-model",
           "models": ["rack-model", "rack-small", "rack-model"], "context_length": 16384,
           "discover_models": False}
    return path, row


def new_chat(ws, rid):
    ws.send(json.dumps({"type": "chat:session:new", "request_id": rid}))
    return frame(ws, "chat:session")["navigation"]["effective_id"]


def test_manual_validation_saves_no_key_and_activation_only_affects_new_chats(tmp_path, provider):
    path, row = configure(tmp_path, provider)
    expected = normalize_endpoint(row)
    name = expected["id"]
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as observer:
            first = native_session(ws)
            frame(observer, "hello")
            before = path.read_bytes()
            manual = send(ws, "validate", "manual", endpoint={**row, "api_key": FIRST})
            assert manual["ok"] and manual["discovery_skipped"] and manual["reachable"] is None
            assert manual["models"] == expected["models"] and path.read_bytes() == before
            reply = send(ws, "save", "offline", endpoint=row)["endpoint"]
            assert reply == {**expected, "credential_count": 0, "has_api_key": False, "is_current": False}
            assert send(ws, "list", "list")[-1] == reply
            assert options(ws, first)["default"]["model"] == "test-A"
            active = send(ws, "activate", "activate", id=name)
            assert active["endpoint"] == {**reply, "is_current": True}
            frame(observer, "config", provider=name, cloud_model="rack-model")
            assert options(ws, first)["current"]["model"] == "test-A"
            other = new_chat(ws, "second")
            assert options(ws, other)["current"]["model"] == "rack-model"
            assert not provider.calls
            submit(ws, other, "go", "Hello")
            assert finish(ws, other, "go") == "Answer from rack-model"
            assert provider.calls[-1]["max_tokens"] == 8192
            updated = send(ws, "save", "edit", endpoint={**reply, "model": "rack-small", "context_length": 0})
            assert updated["endpoint"]["is_current"]
            assert options(ws, other)["current"]["model"] == "rack-model"
            assert options(ws, other)["default"]["model"] == "rack-small"
            settings = json.loads(path.read_bytes())["cloud"]
            assert not any(key.startswith(name + "/") for key in settings["context_windows"])
            assert settings[name + "_model"] == "rack-small"
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == other
            choices = options(ws, other)
            assert choices["current"]["model"] == "rack-model" and choices["default"]["model"] == "rack-small"
            assert len(provider.calls) == 1
        host.shutdown()


def test_bound_secret_immutable_destination_and_retired_route(tmp_path, provider, selected):
    path, row = configure(tmp_path, provider)
    name = "custom-studio-rack"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            first = native_session(ws)
            saved = send(ws, "save", "secure", endpoint={**row, "make_default": True, "api_key": FIRST})["endpoint"]
            assert saved["credential_count"] == 1 and saved["has_api_key"]
            assert saved["id"] == name and saved["is_current"]
            assert options(ws, first)["current"]["provider"] == "custom-fixture"
            old = new_chat(ws, "old")
            before = path.read_bytes()
            for index, changes in enumerate([
                {"base_url": provider.origin + "/other"}, {"api_style": "anthropic"},
                {"wire_transport": "responses"}, {"base_url": "http://127.0.0.1:1/v1", "api_key": SECOND},
                {"api_key": SECOND, "name": SECOND}, {"model": "unqualified", "api_key": SECOND},
            ]):
                send(ws, "save", f"unchanged-{index}", endpoint={**saved, **changes}, blocked=True)
                assert path.read_bytes() == before
            assert not provider.calls
            provider.authorization = "Bearer " + FIRST
            submit(ws, old, "first", "Check the original endpoint.")
            assert finish(ws, old, "first") == "Answer from rack-model"
            assert provider.auth_checks == [True]
            revoked = send(ws, "remove", "drop", id=name)
            assert revoked == {"type": "cloud:custom-endpoint:removed", "request_id": "drop", "operation": "remove",
                               "removed": True, "id": name, "fallback_mode": "local"}
            cloud = json.loads(path.read_bytes())["cloud"]
            assert name not in cloud["credential_pools"] and name + "_model" not in cloud
            assert name not in json.dumps(cloud)
            assert not send(ws, "remove", "already", id=name)["removed"]
            send(ws, "save", "resurrect", endpoint=saved, blocked=True)
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == old
            new = send(ws, "save", "fresh", endpoint={**row, "make_default": True, "api_key": SECOND})["endpoint"]
            assert new["id"] == name + "-2"
            assert options(ws, old)["current"]["provider"] == name
            submit(ws, old, "blocked", "Do not redirect this chat.")
            frame(ws, "chat:rejected", session_id=old, ticket_id="blocked")
            assert len(provider.calls) == 1
            provider.authorization = "Bearer " + SECOND
            chat = new_chat(ws, "fresh")
            submit(ws, chat, "second", "Use the new provider.")
            assert finish(ws, chat, "second") == "Answer from rack-model"
            assert provider.auth_checks == [True, True]
        host.shutdown()


def test_legacy_omitted_endpoint_cannot_be_recreated_with_the_same_id(tmp_path, provider):
    path, row = configure(tmp_path, provider)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            assert options(ws, sid)["current"]["provider"] == "custom-fixture"
        host.shutdown()
    prior = json.loads(path.read_bytes())
    prior["mode"] = "local"
    prior["cloud"].update(provider="anthropic", custom_endpoints=[])
    path.write_text(json.dumps(prior))
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            explicit = {**row, "id": "custom-fixture"}
            send(ws, "save", "stale", endpoint=explicit, blocked=True)
            replacement = send(ws, "save", "new", endpoint={**row, "name": "Fixture"})["endpoint"]
            assert replacement["id"] == "custom-fixture-2"
            assert options(ws, sid)["current"]["provider"] == "custom-fixture"
            submit(ws, sid, "blocked", "Do not reuse a removed provider.")
            frame(ws, "chat:rejected", session_id=sid, ticket_id="blocked")
            assert not provider.calls
        host.shutdown()


def test_rejected_operations_and_external_writes_leave_settings_untouched(tmp_path, provider):
    path, row = configure(tmp_path, provider)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            before = path.read_bytes()
            for index, change in enumerate([
                {"id": ""}, {"id": "custom-future"}, {"id": "openai"}, {"context_length": 1},
                {"api_key": FIRST}, {"api_style": "other"}, {"base_url": provider.origin + "/v1?secret=x"},
                {"base_url": provider.origin + "/v1#test"}, {"base_url": "http://user:pass@127.0.0.1:1/v1"},
                {"base_url": provider.origin + "/a/../b"}, {"base_url": provider.origin + "/%2Fbad"},
                {"models": ["ok", 20]}, {"make_default": "true"}, {"model": "unsupported", "make_default": True},
            ]):
                send(ws, "save", f"bad-{index}", endpoint={**row, **change}, blocked=True)
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as other:
                frame(other, "hello")
                send(other, "list", "read", blocked=True)
                send(other, "save", "new", endpoint=row, blocked=True)
                send(other, "remove", "remove", id="custom-fixture", blocked=True)
            with locked_file(str(path) + ".lock"):
                send(ws, "save", "locked", endpoint=row, blocked=True)
            assert path.read_bytes() == before
            altered = json.loads(before)
            altered["cloud"]["custom_endpoints"][0]["base_url"] = provider.origin + "/changed"
            path.write_text(json.dumps(altered))
            stale = path.read_bytes()
            send(ws, "save", "drift", endpoint=row, blocked=True)
            assert path.read_bytes() == stale and not provider.calls
        host.shutdown()


@pytest.fixture
def discovery():
    state = SimpleNamespace(mode="normal", entered=Event(), release=Event(), disconnected=Event(),
                            calls=[], posts=[])

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_GET(self):
            mode = state.mode
            state.calls.append((self.path, self.headers.get("Authorization"),
                                self.headers.get("x-api-key"), self.headers.get("x-goog-api-key")))
            state.entered.set()
            if mode == "cancel":
                self.connection.settimeout(4)
                if not self.connection.recv(1):
                    state.disconnected.set()
                return
            if mode == "held":
                state.release.wait(5)
            data = json.dumps({"data": [{"id": "rack-model"}, "rack-small", {"name": "rack-small"},
                                        {"id": "β"}, None, {}, " ", "one\ntwo",
                                        FIRST, "Bearer " + FIRST]}).encode()
            if mode == "lots":
                data = json.dumps([{"id": str(i)} for i in range(550)]).encode()
            if mode == "oversize":
                data = b"[" + b" " * (2 * 1024 * 1024) + b"]"
            if mode in ("refused", "malformed"):
                data = json.dumps({"error": FIRST}).encode()
            code = {"redirect": 307, "refused": 401}.get(mode, 200)
            self.send_response(code)
            if mode == "redirect":
                self.send_header("Location", state.base + "/private")
            self.send_header("Content-Type", "application/json")
            if mode != "oversize":
                self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            try:
                self.wfile.write(data)
            except OSError:
                pass

        def do_POST(self):
            state.posts.append(self.headers.get("Authorization"))
            self.rfile.read(int(self.headers["Content-Length"]))
            body = b'data: {"choices":[{"index":0,"finish_reason":"stop","delta":{"content":"OK"}}]}\n\ndata: [DONE]\n\n'
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as httpd:
        state.base = f"http://127.0.0.1:{httpd.server_port}/v1"
        thread = Thread(target=httpd.serve_forever, kwargs={"poll_interval": .05}, daemon=True)
        thread.start()
        try:
            yield state
        finally:
            state.release.set()
            httpd.shutdown()
            thread.join(5)


def test_discovery_requires_an_explicit_action_and_bounds_untrusted_replies(tmp_path, provider, discovery):
    path, row = configure(tmp_path, provider)
    draft = {"name": "Probe", "base_url": discovery.base, "api_key": FIRST}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            before = path.read_bytes()
            for index, value in enumerate([draft, {**draft, "discover_models": False}]):
                reply = send(ws, "validate", f"offline-{index}", endpoint=value)
                assert reply["discovery_skipped"] and reply["reachable"] is None
            draft["discover_models"] = True
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as other:
                frame(other, "hello")
                assert not send(other, "validate", "forbidden", endpoint=draft)["ok"]
            assert not discovery.calls
            for style in ("openai", "responses", "anthropic", "gemini"):
                reply = send(ws, "validate", style, endpoint={**draft, "api_style": style})
                assert reply["ok"] and reply["reachable"]
                assert reply["models"] == ["rack-model", "rack-small", "β"]
                assert discovery.calls[-1] == (
                    "/v1/models", "Bearer " + FIRST if style in {"openai", "responses"} else None,
                    FIRST if style == "anthropic" else None, FIRST if style == "gemini" else None,
                )
            discovery.mode = "lots"
            assert send(ws, "validate", "lots", endpoint=draft)["models"] == [str(i) for i in range(500)]
            for mode, code in (("refused", 401), ("redirect", 307), ("oversize", 200), ("malformed", 200)):
                discovery.mode = mode
                reply = send(ws, "validate", mode, endpoint=draft)
                assert not reply["ok"] and reply["models"] == [] and reply["status_code"] == code
            assert len(discovery.calls) == 9
            assert all(call[0] == "/v1/models" for call in discovery.calls)
            assert path.read_bytes() == before
        host.shutdown()
        assert FIRST not in host.log.read_text()


def test_stored_probes_never_advance_live_rotation_or_publish_stale_results(tmp_path, provider, discovery, selected):
    path, row = configure(tmp_path, provider)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            saved = send(ws, "save", "save", endpoint={
                **row, "base_url": discovery.base, "discover_models": True, "api_key": FIRST, "make_default": True,
            })["endpoint"]
            name = saved["id"]
            command(ws, "add", "second", name, key=SECOND)
            command(ws, "strategy:set", "rotation", name, strategy="round_robin")
            sid = new_chat(ws, "model")
            before = path.read_bytes()
            assert not discovery.calls
            assert not send(ws, "validate", "spoof", endpoint={**saved, "base_url": discovery.base + "/other"})["ok"]
            assert not discovery.calls
            assert send(ws, "validate", "okay", endpoint=saved)["models"] == ["rack-model", "rack-small", "β"]
            assert discovery.calls == [("/v1/models", "Bearer " + FIRST, None, None)]
            submit(ws, sid, "first", "Use the first credential.")
            assert finish(ws, sid, "first") == "OK"
            assert discovery.posts == ["Bearer " + FIRST]
            discovery.entered.clear()
            discovery.mode = "cancel"
            with host.ws() as other:
                frame(other, "hello")
                other.send(json.dumps({"type": "cloud:custom-endpoint:validate", "request_id": "cancel", "endpoint": saved}))
                assert discovery.entered.wait(3)
            assert discovery.disconnected.wait(3)
            submit(ws, sid, "second", "Use the second credential.")
            assert finish(ws, sid, "second") == "OK"
            assert discovery.posts == ["Bearer " + FIRST, "Bearer " + SECOND]
            assert path.read_bytes() == before
            discovery.entered.clear()
            discovery.mode = "held"
            ws.send(json.dumps({"type": "cloud:custom-endpoint:validate", "request_id": "stale", "endpoint": saved}))
            assert discovery.entered.wait(3)
            command(ws, "clear", "clear", name)
            discovery.release.set()
            reply = safe(frame(ws, "cloud:custom-endpoint:validated", request_id="stale"))
            assert not reply["ok"] and not reply["models"]
            assert not send(ws, "validate", "cleared", endpoint=saved)["ok"]
            assert len(discovery.calls) == 3
        host.shutdown()


def test_https_metadata_edit_rechecks_stored_destination_offline(tmp_path, provider, selected):
    path, row = configure(tmp_path, provider)
    unreachable = "https://configured.invalid/v1"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            draft = {**row, "base_url": unreachable}
            send(ws, "save", "requires-key", endpoint=draft, blocked=True)
            saved = send(ws, "save", "bound", endpoint={**draft, "api_key": FIRST})["endpoint"]
            assert saved["base_url"] == unreachable and saved["has_api_key"]
            renamed = send(ws, "save", "renamed", endpoint={**saved, "name": "Private endpoint"})["endpoint"]
            assert renamed["name"] == "Private endpoint" and renamed["has_api_key"]
        host.shutdown()
    document = json.loads(path.read_bytes())
    document["cloud"]["credential_pools"][saved["id"]][0]["base_url"] = "https://different.invalid/v1"
    path.write_text(json.dumps(document))
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            send(ws, "save", "stale", endpoint=saved, blocked=True)
            send(ws, "activate", "unbound", id=saved["id"], blocked=True)
            assert path.read_bytes() == before and not provider.calls
        host.shutdown()

"""Isolated tests of the native Tools & Keys view and explicit account checks."""

import hashlib
import json
import os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread

import pytest

from tests.test_rust_host import BINARY, frame, native_session, provider, running
from tests.test_rust_host_credentials import FIRST, SECOND, command, safe, selected
from tests.test_rust_host_endpoints import discovery
from tests.test_rust_host_web import command as search_command, tools


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")


def settings(ws, op="get", request="query", *, error=None, **fields):
    ws.send(json.dumps({"type": f"service-settings:{op}", "request_id": request, **fields}))
    response = safe(frame(ws, "service-settings:result", operation=op))
    assert response["request_id"] == ("" if request == FIRST else request)
    if error:
        assert response["ok"] is False and "result" not in response
        assert response["error"]["code"] == error and response["error"]["message"]
        return
    assert response["ok"] and "error" not in response
    body = response["result"]
    if op != "get":
        return body["item"]
    rows = {item["id"]: item for item in body["items"]}
    assert len(rows) == len(body["items"])
    return rows


def change(ws, row, key, *, request="write", error=None):
    return settings(ws, "set" if key else "clear", request, error=error,
                    service=row["service"], provider=row["provider"], expected_revision=row["revision"],
                    **({"key": key} if key else {}))


def revision(name, ids=(), source=""):
    payload = json.dumps([name, ids, source], sort_keys=True).encode()
    return hashlib.sha256(payload).hexdigest()


def check(ws, provider, request="check", *, wait=True, **fields):
    ws.send(json.dumps({"type": "cloud:provider:check", "provider": provider, "request_id": request, **fields}))
    if wait:
        result = safe(frame(ws, "cloud:provider:checked", request_id=request))
        assert result["provider"] == provider
        return result["connection"]


def loopback(tmp_path, discovery, *, enabled=True, synthetic=False, custom=False):
    path = tmp_path / "config/llm_config.json"
    config = json.loads(path.read_bytes())
    cloud = config["cloud"]
    if custom:
        row = cloud["custom_endpoints"][0]
        row.update(base_url=discovery.base, discover_models=enabled)
    else:
        cloud.setdefault("provider_options", {})["openai"] = {
            "base_url": discovery.base, "enabled": enabled, "synthetic_auth": synthetic,
            "models": ["rack-model"]
        }
    path.write_text(json.dumps(config))
    return path


def test_service_inventory_encrypted_edits_revision_parity_and_restart(tmp_path, provider, selected):
    path = tmp_path / "config/llm_config.json"
    targets = {
        "browser:browserbase": "https://api.browserbase.com",
        "browser:browser-use": "https://api.browser-use.com",
        "browser:firecrawl": "https://api.firecrawl.dev",
        "models:huggingface": "https://huggingface.co",
        "web:tavily": "https://api.tavily.com",
        "tts:openai": "https://api.openai.com/v1",
        "stt:openai": "https://api.openai.com/v1",
    }
    saved = {}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            before = path.read_bytes()
            rows = settings(ws)
            assert path.read_bytes() == before
            assert any(row["service"] == "messaging" and not row["editable"] for row in rows.values())
            assert not rows["web:searxng"]["editable"]
            assert not rows["stt:local"]["editable"]
            assert rows["models:huggingface"]["settings_category"] == "local-models"
            assert all("config" not in row and "key" not in row for row in rows.values())
            for name, base in targets.items():
                row = rows[name]
                pool = "service-" + name.replace(":", "-")
                assert row["editable"] and not row["configured"] and not row["stored"] and not row["source"]
                assert row["revision"] == revision(pool)
                result = change(ws, row, FIRST)
                assert result["id"] == name
                assert result["source"] == "stored" and result["configured"] and result["stored"]
                [entry] = json.loads(path.read_bytes())["cloud"]["credential_pools"][pool]
                assert entry["base_url"] == base and entry["secret"].startswith(("dpapi:", "fernet:"))
                assert result["revision"] == revision(pool, [[entry["id"], True, 0]], "stored")
                before = path.read_bytes()
                change(ws, row, None, error="revision_conflict")
                assert path.read_bytes() == before
                saved[name] = result
            assert tools(ws)["web_search"]["tavily"]["has_api_key"]
            assert not provider.calls and not provider.searches
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            rows = settings(ws)
            for name, previous in saved.items():
                assert rows[name] == previous
                empty = change(ws, previous, None)
                assert not empty["configured"] and not empty["stored"] and not empty["source"]
                assert empty["revision"] == revision("service-" + name.replace(":", "-"))
            assert not tools(ws)["web_search"]["tavily"]["has_api_key"]
            assert not provider.calls and not provider.searches
        host.shutdown()


def test_service_edits_share_web_and_speech_authority_and_reject_stale_views(tmp_path, provider, selected):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as second:
            native_session(ws)
            frame(second, "hello")
            first = settings(ws)
            search_command(second, "credential:set", "live-edit", key=FIRST, provider="tavily")
            change(ws, first["web:tavily"], SECOND, error="revision_conflict")
            fresh = settings(ws)["web:tavily"]
            assert fresh["stored"]
            assert change(ws, fresh, SECOND)["revision"] != fresh["revision"]
            command(second, "add", "shared", key=FIRST)
            shared = settings(ws)["tts:openai"]
            assert shared["configured"] and not shared["stored"] and shared["source"] == "account"
            change(ws, first["tts:openai"], SECOND, error="revision_conflict")
            updated = change(ws, shared, SECOND)
            assert updated["configured"] and updated["source"] == "stored"
            assert change(ws, updated, None) == shared
            assert not provider.calls and not provider.searches
        host.shutdown()


def test_service_settings_refuse_invalid_detached_and_locked_writes(tmp_path, provider):
    invalid = "invalid_service_setting"
    path = tmp_path / "config/llm_config.json"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            row = settings(ws)["models:huggingface"]
            before = path.read_bytes()
            change(ws, row, FIRST, error="service_setting_failed")
            settings(ws, "get", "", error=invalid)
            settings(ws, "set", FIRST, service="models", provider="huggingface", key=FIRST, error=invalid)
            settings(ws, "set", service="models", provider="huggingface", key=FIRST,
                     expected_revision=row["revision"], base_url=provider.origin, error=invalid)
            for name in ["web:searxng", "browser:other", "messaging:telegram", "models:openai", "tts:local"]:
                service, item = name.split(":")
                settings(ws, "set", service=service, provider=item, key=FIRST, error=invalid)
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
                frame(detached, "hello")
                settings(detached, error=invalid)
                change(detached, row, FIRST, error=invalid)
            assert path.read_bytes() == before
        host.shutdown()


def test_service_writers_compare_inside_the_store_lock(tmp_path, provider, selected):
    with running(tmp_path, mode="native") as host:
        with host.ws() as a, host.ws() as b:
            native_session(a)
            frame(b, "hello")
            for name in ["models:huggingface", "web:tavily", "tts:openai"]:
                previous = settings(a)[name]
                for ws, ticket, token in [(a, "one", FIRST), (b, "two", SECOND)]:
                    ws.send(json.dumps({"type": "service-settings:set", "service": previous["service"],
                                        "provider": previous["provider"], "expected_revision": previous["revision"],
                                        "request_id": ticket, "key": token}))
                results = [safe(frame(ws, "service-settings:result", request_id=ticket))
                           for ws, ticket in [(a, "one"), (b, "two")]]
                [won] = [r for r in results if r["ok"]]
                [lost] = [r for r in results if not r["ok"]]
                assert lost["error"]["code"] == "revision_conflict"
                assert won["result"]["item"] == settings(b)[name]
        host.shutdown()


def test_disabled_and_redirected_service_destinations_cannot_be_enrolled(tmp_path, provider, selected):
    path = tmp_path / "config/llm_config.json"
    data = json.loads(path.read_bytes())
    data["cloud"].setdefault("provider_options", {}).update({
        "service-browser-browserbase": {"enabled": False},
        "service-browser-browser-use": {"base_url": provider.origin},
        "service-web-tavily": {"base_url": provider.origin},
    })
    path.write_text(json.dumps(data))
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            rows = settings(ws)
            before = path.read_bytes()
            for name in ["browser:browserbase", "browser:browser-use", "web:tavily"]:
                change(ws, rows[name], FIRST, error="service_setting_failed")
                assert path.read_bytes() == before
            row = change(ws, rows["models:huggingface"], "  " + FIRST + " ")
            assert row["configured"] and not provider.calls
            if os.name != "nt":
                from cryptography.fernet import Fernet
                store = Fernet((tmp_path / "private/secretstore.key").read_bytes())
                [saved] = json.loads(path.read_bytes())["cloud"]["credential_pools"]["service-models-huggingface"]
                assert store.decrypt(saved["secret"].removeprefix("fernet:").encode()).decode() == FIRST
        host.shutdown()


def test_provider_check_is_explicit_scoped_and_redirect_safe(tmp_path, provider, discovery, selected):
    path = loopback(tmp_path, discovery)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            command(ws, "add", "wrong-origin", key=FIRST, rejected=True)
            command(ws, "add", "cloud-edit", key=FIRST, base_url=discovery.base)
            settings(ws)
            before = path.read_bytes()
            assert not discovery.calls
            assert check(ws, "openai", "")["state"] == "unchecked"
            assert check(ws, "openai", "inject", base_url=provider.origin)["state"] == "unchecked"
            assert check(ws, "openai", "no-key", key=SECOND)["state"] == "unchecked"
            for helper in ("ollama", "hermes", "openai-codex"):
                assert check(ws, helper, "helper-" + helper)["state"] == "unchecked"
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
                frame(detached, "hello")
                assert check(detached, "openai")["state"] == "unchecked"
            assert not discovery.calls
            for index, mode in enumerate(("normal", "redirect", "oversize", "malformed", "refused", "lots"), 1):
                discovery.mode = mode
                status = check(ws, "openai", mode)
                assert status["state"] == ("ready" if mode == "normal" else "unavailable")
                assert status["checked_at"] > 0 and status["detail"]
                if mode == "normal":
                    assert "inference has not been tested" in status["detail"]
                assert discovery.calls == [("/v1/models", "Bearer " + FIRST, None, None)] * index
            assert not discovery.posts and not provider.calls
            assert path.read_bytes() == before
        host.shutdown()


def test_provider_check_ignores_stale_success_after_replacing_key(tmp_path, provider, discovery, selected):
    loopback(tmp_path, discovery)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            command(ws, "add", "cloud-edit", key=FIRST, base_url=discovery.base)
            discovery.mode = "held"
            check(ws, "openai", "held", wait=False)
            assert discovery.entered.wait(5)
            command(ws, "clear", "removed")
            discovery.release.set()
            result = safe(frame(ws, "cloud:provider:checked", request_id="held"))
            assert result["connection"]["state"] == "unchecked"
            assert check(ws, "openai", "cleared")["state"] == "unavailable"
            assert discovery.calls == [("/v1/models", "Bearer " + FIRST, None, None)]
        host.shutdown()


@pytest.mark.parametrize("enabled", [False, True])
def test_custom_probe_needs_discovery_consent_and_stops_on_disconnect(tmp_path, provider, discovery, enabled):
    loopback(tmp_path, discovery, enabled=enabled, custom=True)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            result = check(ws, "custom-fixture")
            assert result["state"] == ("ready" if enabled else "unavailable")
            if enabled:
                assert discovery.calls == [("/v1/models", None, None, None)]
                discovery.mode = "cancel"
                discovery.entered.clear()
                check(ws, "custom-fixture", "closed", wait=False)
                assert discovery.entered.wait(5)
            else:
                assert not discovery.calls
        if enabled:
            assert discovery.disconnected.wait(5)
        host.shutdown()


def test_saved_custom_provider_check_never_falls_back_to_keyless(tmp_path, provider, discovery, selected):
    path = loopback(tmp_path, discovery, custom=True)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            command(ws, "add", "one", "custom-fixture", key=FIRST)
            command(ws, "add", "two", "custom-fixture", key=SECOND)
            command(ws, "strategy:set", "rotation", "custom-fixture", strategy="round_robin")
            before = path.read_bytes()
            assert not discovery.calls
            for request in ("first", "repeat"):
                assert check(ws, "custom-fixture", request)["state"] == "ready"
            assert discovery.calls == [("/v1/models", "Bearer " + FIRST, None, None)] * 2
            assert before == path.read_bytes()
            command(ws, "clear", "removed", "custom-fixture")
            assert check(ws, "custom-fixture", "removed")["state"] == "unavailable"
            assert len(discovery.calls) == 2
        host.shutdown()


@pytest.mark.parametrize("enabled", [True, False])
def test_synthetic_built_in_requires_enabled_destination_and_no_drift(tmp_path, provider, discovery, enabled):
    path = loopback(tmp_path, discovery, enabled=enabled, synthetic=True)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            assert not discovery.calls
            result = check(ws, "openai", "explicit")
            assert result["state"] == ("ready" if enabled else "unavailable")
            data = json.loads(path.read_bytes())
            data["cloud"]["provider_options"]["openai"]["base_url"] = provider.origin + "/v1"
            path.write_text(json.dumps(data))
            assert check(ws, "openai", "drift")["state"] != "ready"
            expected = [("/v1/models", "Bearer variant1-loopback-fixture", None, None)]
            assert discovery.calls == (expected if enabled else [])
        host.shutdown()


def test_provider_listing_uses_the_right_wire_credentials_and_ignores_unusable_models(tmp_path, provider, selected):
    calls = []

    class Listing(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            calls.append((self.path, self.headers.get("authorization"), self.headers.get("x-api-key"),
                          self.headers.get("x-goog-api-key"), self.headers.get("anthropic-version")))
            models = {"data": [{"id": "local-listing"}]}
            if self.path.startswith("/gemini/"):
                method = "embedContent" if len(calls) == 3 else "streamGenerateContent"
                models = {"models": [{"name": "models/local-listing", "supportedGenerationMethods": [method]}]}
            body = json.dumps(models).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with ThreadingHTTPServer(("127.0.0.1", 0), Listing) as httpd:
        origin = f"http://127.0.0.1:{httpd.server_port}"
        thread = Thread(target=httpd.serve_forever, kwargs={"poll_interval": .05}, daemon=True)
        thread.start()
        try:
            path = tmp_path / "config/llm_config.json"
            data = json.loads(path.read_bytes())
            bases = {"anthropic": origin + "/claude", "gemini": origin + "/gemini/v1beta",
                     "opencode-go": origin + "/zen/go/v1"}
            data["cloud"].setdefault("provider_options", {}).update({
                name: {"base_url": url, "models": ["local-listing"]} for name, url in bases.items()
            })
            path.write_text(json.dumps(data))
            with running(tmp_path, mode="native") as host:
                with host.ws() as ws:
                    native_session(ws)
                    for name, url in bases.items():
                        command(ws, "add", "add-" + name, name, key=FIRST, base_url=url)
                        assert check(ws, name, name)["state"] == "ready"
                        if name == "gemini":
                            assert check(ws, name, "embedding-only")["state"] == "unavailable"
                    gemini = ("/gemini/v1beta/models?pageSize=100", None, None, FIRST, None)
                    assert calls == [("/claude/v1/models", None, FIRST, None, "2023-06-01"),
                                     gemini, gemini, ("/zen/go/v1/models", "Bearer " + FIRST, None, None, None)]
                    assert not provider.calls
                host.shutdown()
        finally:
            httpd.shutdown()
            thread.join(5)


def test_web_settings_and_managed_search_cannot_publish_conflicting_ports(tmp_path, provider):
    config = tmp_path / "config/tools.json"
    config.write_text(json.dumps({"web_search": {"provider": "disabled", "searxng": {
        "managed": False, "autostart": False, "port": 17934, "container_name": "offline-fixture"
    }}}))
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            result = search_command(ws, "set", "select", provider="searxng", options={"language": "en"})
            live = result["searxng"]
            assert live["container_name"] == "offline-fixture" and not live["running"] and not live["ready"]
            assert live["base_url"] == "http://127.0.0.1:17934"
            assert next(r for r in result["providers"] if r["id"] == "searxng")["config"]["language"] == "en"
            before = config.read_bytes()
            search_command(ws, "set", "conflict", denied=True, searxng_base_url="http://127.0.0.1:17935")
            assert config.read_bytes() == before
            assert tools(ws)["web_search"]["searxng"] == live
            assert not provider.calls and not provider.searches
        host.shutdown()

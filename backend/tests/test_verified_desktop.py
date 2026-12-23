from contextlib import contextmanager
import json

import pytest

from llm_cloud_stream import call_openai
from model_runtime.context import LocalModelMismatch
from model_runtime.desktop_provider import BASES
from tests.test_cloud_stream_reliability import _router
from tests.test_rust_host_local_attachment import ANSWER, Handler, Listener, PRIVATE


MODELS = {"hermes": "test/model:free", "ollama": "test:cloud", "lmstudio": "test/model"}


class Desktop(Handler):
    def record(self):
        super().record()
        self.server.ports.append(self.client_address[1])
        self.server.headers_seen.append(self.headers.get("Authorization"))

    def do_GET(self):
        self.record()
        server = self.server
        model = server.model
        if server.mode == "wrong":
            model += "-other"
        payload = {
            "/health": {"status": "ok", "upstream": "Nous Portal", "authenticated": server.mode != "signed-out"},
            "/api/version": {"version": "bad" if server.mode == "version" else "0.15.2"},
            "/api/tags": {"models": [{"name": model, "model": model}]},
            "/v1/models": {"data": [{"id": model}]},
        }[self.path]
        body = json.dumps(payload).encode()
        if server.mode == "duplicate":
            body = body[:-1] + b"," + body[1:]
        self.send_response(200)
        if server.mode == "closed" or (server.mode == "first" and len(server.requests) == 1):
            self.send_header("Connection", "close")
            self.close_connection = True
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


@contextmanager
def desktop(monkeypatch, provider, mode):
    with Listener() as server:
        server.RequestHandlerClass = Desktop
        server.model = MODELS[provider]
        server.ports = []
        server.headers_seen = []
        server.mode = mode
        router = _router()
        base = server.origin + "/v1"
        monkeypatch.setitem(BASES, provider, base)

        async def prompt(key="", **options):
            return [chunk async for chunk in call_openai(
                router, [{"role": "user", "content": PRIVATE}], {"max_tokens": 32}, key,
                label=provider, model=server.model, base=options.get("base", base),
            )]
        yield server, router, prompt


@pytest.mark.asyncio
@pytest.mark.parametrize("provider", list(MODELS))
@pytest.mark.parametrize("mode", ["closed", "wrong", "duplicate", "valid"])
async def test_only_send_on_the_connection_that_proved_the_model(monkeypatch, provider, mode):
    with desktop(monkeypatch, provider, mode) as (server, _, prompt):
        if mode == "valid":
            assert await prompt() == [ANSWER]
            paths = {"hermes": ["/health", "/v1/models"], "ollama": ["/api/version", "/api/tags"],
                     "lmstudio": ["/v1/models"]}[provider]
            assert server.requests == [("GET", path) for path in paths] + [("POST", "/v1/chat/completions")]
            assert PRIVATE in json.dumps(server.posts)
            assert len(set(server.ports)) == 1
        else:
            with pytest.raises(LocalModelMismatch):
                await prompt()
            assert not server.posts
        assert not server.sent_credentials


@pytest.mark.asyncio
@pytest.mark.parametrize("provider,mode", [("hermes", "signed-out"), ("ollama", "version")])
async def test_recheck_identity_before_listing(monkeypatch, provider, mode):
    with desktop(monkeypatch, provider, mode) as (server, _, prompt):
        with pytest.raises(LocalModelMismatch):
            await prompt()
        assert len(server.requests) == 1
        assert not server.posts


@pytest.mark.asyncio
@pytest.mark.parametrize("provider", list(MODELS))
async def test_reject_unreviewed_key_or_other_address_before_any_request(monkeypatch, provider):
    with desktop(monkeypatch, provider, "valid") as (server, _, prompt), Listener() as other:
        with pytest.raises(LocalModelMismatch):
            await prompt("fake-secret")
        with pytest.raises(LocalModelMismatch):
            await prompt(base=other.origin + "/v1")
        assert not server.requests and not other.requests


@pytest.mark.asyncio
async def test_provider_mismatch_is_terminal_even_with_a_fallback_chain(monkeypatch):
    with desktop(monkeypatch, "lmstudio", "closed") as (server, router, _):
        router.cfg["cloud"].update(provider="lmstudio", lmstudio_model=server.model)
        monkeypatch.setattr(router, "get_cloud_model", lambda provider: server.model)
        monkeypatch.setattr(router, "provider_base_url", lambda *args: server.origin + "/v1")
        monkeypatch.setattr(router, "validate_model_request", lambda **kwargs: None)
        from model_runtime.recovery_authority import legacy_chain
        router.set_fallback_chain(["openai"])
        assert legacy_chain(router)[1] == ["openai"]
        from model_providers import CredentialLease

        def leases(name):
            assert name == "lmstudio"
            return [CredentialLease(name, "anonymous", "anonymous", "", source="anonymous")]
        monkeypatch.setattr(router, "_credential_leases", leases)
        with pytest.raises(LocalModelMismatch):
            _ = [chunk async for chunk in router._call_cloud(
                [{"role": "user", "content": PRIVATE}], {"max_tokens": 32},
            )]
        assert server.requests == [("GET", "/v1/models")]
        assert not server.posts

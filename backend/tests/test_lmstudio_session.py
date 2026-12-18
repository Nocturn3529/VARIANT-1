import asyncio
from contextlib import contextmanager
from dataclasses import replace
import json
import time
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

import ws_config
from model_runtime.context import LocalModelMismatch
from model_runtime.provider_accounts import account_snapshot, invalidate_account
from model_providers import credentials
from tests.test_verified_desktop import Desktop, desktop
from tests.test_rust_host_local_attachment import ANSWER, Listener, PRIVATE


PROVIDER = "lmstudio"
KEY = "fake-local-authorization"
REVIEW = {"type": "cloud:provider:check", "request_id": "local-fixture", "provider": PROVIDER,
          "check_desktop": True, "use_saved_key": True, "expected_revision": 7}


class DelayedEnd(Desktop):
    def do_POST(self):
        self.record()
        self.server.posts.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
        event = {"choices": [{"delta": {"content": ANSWER}, "index": 0, "finish_reason": "stop"}]}
        body = f"data: {json.dumps(event)}\n\ndata: [DONE]\n\n".encode()
        self.send_response(200)
        self.send_header("Transfer-Encoding", "chunked")
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        self.wfile.write(f"{len(body):x}\r\n".encode() + body + b"\r\n")
        self.wfile.flush()
        time.sleep(0.15)
        self.wfile.write(b"0\r\n\r\n")


@contextmanager
def keyed(monkeypatch, mode="valid"):
    with desktop(monkeypatch, PROVIDER, mode) as (server, router, prompt):
        cfg = router.cfg["cloud"]
        cfg["credential_revisions"] = {PROVIDER: 7}
        cfg["credential_pools"] = {PROVIDER: [{"id": "fixture", "enabled": True, "secret": KEY, "status": "ready"}]}
        monkeypatch.setattr(credentials.secretstore, "decrypt", lambda value: value)
        original = router.provider_profile
        profile = replace(original(PROVIDER), base_url=server.origin + "/v1")
        monkeypatch.setattr(router, "provider_profile", lambda p: profile if p == PROVIDER else original(p))
        assert router.provider_base_url(PROVIDER) == server.origin + "/v1"
        assert router._credential_leases(PROVIDER)[0].secret == KEY
        yield server, router, prompt


async def check(router, *, msg=None, role="main"):
    calls = {}

    def register(*names):
        def add(fn):
            calls.update(dict.fromkeys(names, fn))
            return fn
        return add
    ws_config.register(register)
    models = SimpleNamespace(config_status=lambda: {})
    srv = SimpleNamespace(router=router, hub=SimpleNamespace(broadcast=AsyncMock()),
                          engine_status_message=lambda: {}, require_runtime=lambda: SimpleNamespace(models=models))
    reply = asyncio.get_running_loop().create_future()

    async def send_json(value):
        reply.set_result(value)
    await calls[REVIEW["type"]](srv, SimpleNamespace(send_json=send_json),
                                SimpleNamespace(view_role=role), dict(REVIEW if msg is None else msg))
    result = await asyncio.wait_for(reply, timeout=3)
    assert result["request_id"] == REVIEW["request_id"]
    assert KEY not in json.dumps(result)
    return result["connection"]["state"]


@pytest.mark.asyncio
@pytest.mark.parametrize("mode", ["passive", "old", "detached", "revision", "key", "request", "endpoint", "disabled"])
async def test_key_never_sent_without_current_explicit_review(monkeypatch, mode):
    with keyed(monkeypatch) as (server, router, prompt), Listener() as other:
        if mode == "passive":
            with pytest.raises((ValueError, RuntimeError)):
                await router.list_cloud_models(PROVIDER, start_if_needed=False)
        else:
            msg = dict(REVIEW)
            if mode == "old":
                del msg["expected_revision"], msg["use_saved_key"], msg["check_desktop"]
            if mode == "revision":
                msg["expected_revision"] = 6
            if mode == "key":
                msg["use_saved_key"] = 1
            if mode == "request":
                msg["provider"] = "lm-studio"
            if mode == "endpoint":
                monkeypatch.setattr(router, "provider_base_url", lambda *_: other.origin + "/v1")
            if mode == "disabled":
                router.cfg["cloud"]["credential_pools"][PROVIDER][0]["enabled"] = False
            assert await check(router, msg=msg, role="detached_chat" if mode == "detached" else "main") != "ready"
        with pytest.raises(LocalModelMismatch):
            await prompt(KEY)
        assert not server.requests and not other.requests


@pytest.mark.asyncio
async def test_closed_listing_does_not_authorize_another_connection(monkeypatch):
    with keyed(monkeypatch, "closed") as (server, router, prompt):
        assert await check(router) != "ready"
        server.mode = "valid"
        with pytest.raises(LocalModelMismatch):
            await prompt(KEY)
        assert server.requests == [("GET", "/v1/models")]
        assert server.headers_seen == ["Bearer " + KEY]


@pytest.mark.asyncio
@pytest.mark.parametrize("delayed", [False, True])
async def test_reuse_only_the_exact_reviewed_connection_and_drain_stream(monkeypatch, delayed):
    with keyed(monkeypatch) as (server, router, prompt):
        if delayed:
            server.RequestHandlerClass = DelayedEnd
        assert await check(router) == "ready"
        assert await router.list_cloud_models(PROVIDER, start_if_needed=False) == [server.model]
        assert len(server.requests) == 1
        for _ in range(2):
            assert await prompt(KEY) == [ANSWER]
        assert server.requests == [("GET", "/v1/models")] + [
            ("GET", "/v1/models"), ("POST", "/v1/chat/completions")] * 2
        assert len(set(server.ports)) == 1
        assert server.headers_seen == ["Bearer " + KEY] * 5
        assert all(PRIVATE in json.dumps(post) for post in server.posts)
        invalidate_account(router, PROVIDER)
        with pytest.raises(LocalModelMismatch):
            await prompt(KEY)
        assert len(server.requests) == 5


@pytest.mark.asyncio
@pytest.mark.parametrize("mutation", ["revision", "secret", "model", "closed", "reviewed_models"])
async def test_connection_and_models_expire_together(monkeypatch, mutation):
    with keyed(monkeypatch) as (server, router, prompt):
        assert await check(router) == "ready"
        if mutation == "revision":
            router.cfg["cloud"]["credential_revisions"][PROVIDER] += 1
        if mutation == "secret":
            router.cfg["cloud"]["credential_pools"][PROVIDER][0]["secret"] = "different"
        if mutation == "model":
            server.mode = "wrong"
        if mutation == "closed":
            server.mode = "closed"
        if mutation == "reviewed_models":
            server.model = "different"
        with pytest.raises(LocalModelMismatch):
            await prompt(KEY)
        assert not server.posts and len(set(server.ports)) == 1
        assert len(server.requests) == (2 if mutation in {"closed", "model"} else 1)
        assert account_snapshot(router, PROVIDER)["state"] != "ready"


@pytest.mark.asyncio
async def test_pending_check_revoked_during_listing(monkeypatch):
    class Held(Desktop):
        def do_GET(self):
            self.server.listing.set()
            self.server.allow_listing.wait(2)
            try:
                super().do_GET()
            except OSError:
                pass

    with keyed(monkeypatch) as (server, router, prompt):
        server.allow_listing.clear()
        server.RequestHandlerClass = Held
        task = asyncio.create_task(check(router))
        try:
            assert await asyncio.to_thread(server.listing.wait, 2)
            with pytest.raises(LocalModelMismatch):
                await prompt(KEY)
            invalidate_account(router, PROVIDER)
        finally:
            server.allow_listing.set()
        assert await task != "ready"
        assert account_snapshot(router, PROVIDER)["state"] != "ready"
        assert not server.posts
        assert len(server.sockets) == 1


@pytest.mark.asyncio
async def test_recheck_does_not_transfer_prepared_requests(monkeypatch):
    from model_runtime.desktop_provider import desktop_options
    import httpx

    with keyed(monkeypatch) as (server, router, _):
        url = server.origin + "/v1/chat/completions"
        assert await check(router) == "ready"
        options = desktop_options(router, PROVIDER, server.model, KEY, url, server.model)
        assert await check(router) == "ready"
        async with httpx.AsyncClient(trust_env=False, **options) as client:
            with pytest.raises(LocalModelMismatch):
                await client.post(url, headers={"Authorization": "Bearer " + KEY}, json={"prompt": PRIVATE})
        assert server.requests == [("GET", "/v1/models")] * 2
        assert len(set(server.ports)) == 2
        invalidate_account(router, PROVIDER)


@pytest.mark.asyncio
async def test_simultaneous_chats_share_only_the_approved_socket(monkeypatch):
    with keyed(monkeypatch) as (server, router, prompt):
        server.RequestHandlerClass = DelayedEnd
        assert await check(router) == "ready"
        assert await asyncio.gather(prompt(KEY), prompt(KEY)) == [[ANSWER], [ANSWER]]
        assert len(server.posts) == 2 and len(set(server.ports)) == 1
        invalidate_account(router, PROVIDER)


@pytest.mark.asyncio
async def test_anonymous_listing_has_no_credential_or_approval_side_effect(monkeypatch):
    with keyed(monkeypatch) as (server, router, prompt):
        del router.cfg["cloud"]["credential_pools"][PROVIDER]
        assert await router.list_cloud_models(PROVIDER, start_if_needed=False) == [server.model]
        assert await prompt() == [ANSWER]
        assert not server.sent_credentials
        assert server.ports[0] != server.ports[1] == server.ports[2]
        with pytest.raises(LocalModelMismatch):
            await prompt(KEY)


@pytest.mark.asyncio
async def test_lost_connection_after_reply_requires_another_explicit_check(monkeypatch):
    class CloseAfterReply(Desktop):
        def do_POST(self):
            super().do_POST()
            self.close_connection = True

    with keyed(monkeypatch) as (server, router, prompt):
        server.RequestHandlerClass = CloseAfterReply
        assert await check(router) == "ready"
        assert await prompt(KEY) == [ANSWER]
        with pytest.raises(LocalModelMismatch):
            await prompt(KEY)
        assert len(server.requests) == 3
        assert len(server.posts) == 1 and len(set(server.ports)) == 1
        assert account_snapshot(router, PROVIDER)["state"] != "ready"
        server.RequestHandlerClass = Desktop
        assert await check(router) == "ready"
        assert await prompt(KEY) == [ANSWER]
        assert len(server.posts) == 2 and len(set(server.ports)) == 2
        invalidate_account(router, PROVIDER)


@pytest.mark.asyncio
async def test_replacing_a_credential_while_reading_models_blocks_the_prompt(monkeypatch):
    class HoldRecheck(Desktop):
        def do_GET(self):
            if self.server.requests:
                self.server.listing.set()
                self.server.allow_listing.wait(2)
            super().do_GET()

    with keyed(monkeypatch) as (server, router, prompt):
        server.RequestHandlerClass = HoldRecheck
        assert await check(router) == "ready"
        server.allow_listing.clear()
        current = asyncio.create_task(prompt(KEY))
        try:
            assert await asyncio.to_thread(server.listing.wait, 2)
            router.cfg["cloud"]["credential_revisions"][PROVIDER] = 8
        finally:
            server.allow_listing.set()
        with pytest.raises(LocalModelMismatch):
            await current
        assert server.requests == [("GET", "/v1/models")] * 2
        assert not server.posts and account_snapshot(router, PROVIDER)["state"] != "ready"


@pytest.mark.asyncio
@pytest.mark.parametrize("mode", ["two", "base", "wrong_origin", "mismatched_wire"])
async def test_only_one_exact_builtin_provider_credential_can_be_approved(monkeypatch, mode):
    with keyed(monkeypatch) as (server, router, _):
        records = router.cfg["cloud"]["credential_pools"][PROVIDER]
        if mode == "two":
            records.append({"id": "other", "secret": "other"})
        if mode == "base":
            records[0]["base_url"] = server.origin + "/alternate/v1"
        if mode == "wrong_origin":
            monkeypatch.setattr(router.provider_registry, "origin", lambda _: {"kind": "custom"})
        if mode == "mismatched_wire":
            original = router.provider_profile(PROVIDER)
            monkeypatch.setattr(router, "provider_profile", lambda _: replace(original, api_style="anthropic"))
        assert await check(router) != "ready"
        assert not server.requests


@pytest.mark.asyncio
async def test_router_cannot_dispatch_before_approval_or_after_disconnect(monkeypatch):
    with keyed(monkeypatch) as (server, router, _):
        router.cfg["cloud"].update(provider=PROVIDER)
        monkeypatch.setattr(router, "get_cloud_model", lambda _: server.model)
        monkeypatch.setattr(router, "validate_model_request", lambda **_: None)

        async def call():
            return [chunk async for chunk in router._call_cloud(
                [{"role": "user", "content": PRIVATE}], {"max_tokens": 32}
            )]

        with pytest.raises(LocalModelMismatch):
            await call()
        assert not server.requests
        assert await check(router) == "ready"
        assert await call() == [ANSWER]
        assert await call() == [ANSWER]
        assert router.credential_pools.revision(PROVIDER) == 7
        router.clear_provider_recovery_cooldown(PROVIDER)
        with pytest.raises(LocalModelMismatch):
            await call()
        assert len(server.requests) == 5 and len(server.posts) == 2


@pytest.mark.asyncio
@pytest.mark.parametrize("transport", ["anthropic", "responses"])
async def test_reject_mismatched_model_transport_before_any_dispatch(monkeypatch, transport):
    from llm_cloud_stream import call_cloud_once
    with keyed(monkeypatch) as (server, router, _):
        profile = SimpleNamespace(name=PROVIDER, api_style="anthropic" if transport == "anthropic" else "openai",
                                  wire_transport=transport)
        with pytest.raises(LocalModelMismatch):
            _ = [item async for item in call_cloud_once(
                router, profile, router._credential_leases(PROVIDER)[0], server.model, [], {}, False, None, 0
            )]
        assert not server.requests

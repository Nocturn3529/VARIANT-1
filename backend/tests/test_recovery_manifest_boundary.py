import asyncio
from contextlib import nullcontext

import httpx
import pytest

from model_runtime.llama_server import LocalEngineError
from tests.test_provider_recovery import consume
from tests.test_recovery_authority import setup
from tests.test_recovery_destination_guard import ENDPOINT, PRIMARY, PROVIDER, TARGET, open_router


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ["legacy", "backup", "auxiliary"])
@pytest.mark.parametrize("change", ["steady", "observer_failure", "revoke", "replace", "revoke_and_fail"])
async def test_approved_request_is_rechecked_after_receipt_before_httpx_dispatch(
    tmp_path, monkeypatch, kind, change,
):
    if kind == "legacy":
        live = open_router(tmp_path)
        live.save_custom_endpoint(ENDPOINT)
        live.set_fallback_chain([PROVIDER])
    else:
        live = setup(tmp_path, TARGET)
    records = []
    sent = []
    normal = live._credential_leases
    real_client = httpx.AsyncClient

    async def refresh(_provider):
        return True

    async def record(row):
        records.append(row["route"]["provider"])
        await asyncio.sleep(0)
        if change == "observer_failure":
            raise RuntimeError("unavailable observer")
        if change == "steady":
            return
        if kind == "legacy":
            live.set_fallback_chain([PROVIDER] if change == "replace" else [])
        else:
            live.configure_provider_recovery(
                live.provider_recovery_policy() if change == "replace" else {"enabled": False}
            )
        if change == "revoke_and_fail":
            raise RuntimeError("synthetic observer failure")

    async def intercept(request):
        sent.append((request.method, str(request.url)))
        return httpx.Response(200, text=(
            'data: {"choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}]}\n\n'
            'data: [DONE]\n\n'
        ), headers={"content-type": "text/event-stream"})

    def client(**kwargs):
        return real_client(**{**kwargs, "transport": httpx.MockTransport(intercept)})

    monkeypatch.setattr(httpx, "AsyncClient", client)
    monkeypatch.setattr(live, "_credential_leases", lambda name: normal(name) if name == PROVIDER else [])
    monkeypatch.setattr(live, "_record_model_request_manifest", record)
    monkeypatch.setattr(live, "ensure_oauth_fresh", refresh)
    monkeypatch.setattr("llm_recovery.context_limit_tokens", lambda *_: 8192)
    scope = nullcontext() if kind == "legacy" else live.bind_model_route(PRIMARY)
    error = None
    answer = None
    with scope:
        try:
            answer = await consume(live, recovery_profile="internal_prose" if kind == "auxiliary" else "")
        except (LocalEngineError, ValueError) as exc:
            error = exc
        finally:
            await live._manifest_bus.stop()
    assert records == [PROVIDER], repr(error)
    if change in {"steady", "observer_failure"}:
        assert sent == [("POST", ENDPOINT["base_url"] + "/chat/completions")]
        assert answer == ["ok"]
    else:
        assert sent == []
        assert error is not None


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ["legacy", "backup"])
@pytest.mark.parametrize("change", ["steady", "connection", "verification"])
async def test_local_transport_rechecks_ownership_after_verification_before_post(
    tmp_path, monkeypatch, kind, change,
):
    from contextlib import asynccontextmanager
    import httpcore
    from model_providers import CredentialLease
    from model_runtime.desktop_provider import DesktopProvider

    target = {"mode": "cloud", "provider": "lmstudio", "model": "fixture"}
    if kind == "legacy":
        live = open_router(tmp_path)
        live.cfg["cloud"]["lmstudio_model"] = target["model"]
        live.set_fallback_chain(["lmstudio"])
    else:
        live = setup(tmp_path, target)

    seen = []

    def revoke():
        if kind == "legacy":
            live.set_fallback_chain([])
        else:
            live.configure_provider_recovery({"enabled": False})

    async def refresh(_provider):
        return True

    async def content(body):
        yield body

    class Socket:
        def is_available(self):
            return True

        @asynccontextmanager
        async def stream(self, method, url, **kw):
            seen.append((method, httpx.URL(url).path))
            if change == "verification":
                revoke()
            yield httpcore.Response(200, content=content(b'{"data":[{"id":"fixture"}]}'))

        async def handle_async_request(self, request):
            seen.append((request.method.decode(), request.url.target.decode()))
            return httpcore.Response(200, content=content(
                b'data: {"choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}]}\n\n'
                b'data: [DONE]\n\n'
            ))

    async def socket(_transport, url):
        if change == "connection":
            revoke()
        return Socket()

    async def unexpected(*_args, **_kwargs):
        pytest.fail("unexpected network access")

    monkeypatch.setattr(DesktopProvider, "_socket", socket)
    monkeypatch.setattr(httpx.AsyncHTTPTransport, "handle_async_request", unexpected)
    monkeypatch.setattr(live, "ensure_oauth_fresh", refresh)
    monkeypatch.setattr(live, "_credential_leases", lambda name: [
        CredentialLease(name, "one", "Fixture", "", source="anonymous")
    ] if name == "lmstudio" else [])
    monkeypatch.setattr("llm_recovery.context_limit_tokens", lambda *_: 8192)
    scope = nullcontext() if kind == "legacy" else live.bind_model_route(PRIMARY)
    with scope:
        try:
            answer = await consume(live)
        except (ValueError, LocalEngineError) as error:
            assert change != "steady", repr(error)
        else:
            assert answer == ["ok"]
        finally:
            await live._manifest_bus.stop()

    expected = [] if change == "connection" else [("GET", "/v1/models")]
    if change == "steady":
        expected.append(("POST", "/v1/chat/completions"))
    assert seen == expected


@pytest.mark.asyncio
@pytest.mark.parametrize("point", ["steady", "wait", "listing"])
async def test_revoking_recovery_does_not_let_a_reviewed_local_account_send_a_late_prompt(
    monkeypatch, point,
):
    from model_runtime import lmstudio, recovery_authority
    from model_runtime.context import LocalModelMismatch
    from tests.test_lmstudio_session import ANSWER, KEY, check, keyed

    with keyed(monkeypatch) as (server, live, prompt):
        try:
            assert await check(live) == "ready"
            live.cfg["cloud"]["lmstudio_model"] = server.model
            live.set_fallback_chain(["lmstudio"])
            stamp, routes = recovery_authority.legacy_chain(live)
            assert stamp and routes == ["lmstudio"]
            socket = lmstudio.Session._socket
            listing = lmstudio.Session.listing

            async def open_socket(self, url):
                connection = await socket(self, url)
                if point == "wait":
                    live.set_fallback_chain([])
                return connection

            async def read_models(self, connection):
                models = await listing(self, connection)
                if point == "listing":
                    live.set_fallback_chain([])
                return models

            monkeypatch.setattr(lmstudio.Session, "_socket", open_socket)
            monkeypatch.setattr(lmstudio.Session, "listing", read_models)
            with recovery_authority.dispatch(live, legacy_stamp=stamp):
                if point == "steady":
                    assert await prompt(KEY) == [ANSWER]
                else:
                    with pytest.raises(LocalModelMismatch):
                        await prompt(KEY)
            assert len(set(server.ports)) == 1
            assert server.requests == [("GET", "/v1/models")] * (1 if point == "wait" else 2) + (
                [("POST", "/v1/chat/completions")] if point == "steady" else []
            )
            assert len(server.posts) == int(point == "steady")
        finally:
            await lmstudio.shutdown(live)
            await live._manifest_bus.stop()


@pytest.mark.asyncio
async def test_deferred_request_cannot_outlive_an_approved_dispatch(tmp_path, monkeypatch):
    from model_runtime import recovery_authority
    from model_runtime.request_manifest import model_request_event_hooks

    live = open_router(tmp_path)
    live.save_custom_endpoint(ENDPOINT)
    live.set_fallback_chain([PROVIDER])
    stamp, _ = recovery_authority.legacy_chain(live)
    start = asyncio.Event()
    proceed = asyncio.Event()
    delivered = []

    async def record(_receipt):
        start.set()
        await proceed.wait()

    async def intercept(request):
        delivered.append(request.method)
        return httpx.Response(200)

    monkeypatch.setattr(live, "_record_model_request_manifest", record)
    with recovery_authority.dispatch(live, legacy_stamp=stamp):
        hooks = model_request_event_hooks(
            live, provider=PROVIDER, api_style="openai", transport="chat_completions",
            adapter="openai.chat_completions", adapter_version="2", model="fixture",
            source_messages=[], payload={"messages": []},
        )
        client = httpx.AsyncClient(event_hooks=hooks, transport=httpx.MockTransport(intercept))
        attempt = asyncio.create_task(client.post(ENDPOINT["base_url"], json={"messages": []}))
        await asyncio.wait_for(start.wait(), timeout=2)
    proceed.set()
    try:
        with pytest.raises(ValueError, match="Review"):
            await attempt
    finally:
        await client.aclose()
    assert delivered == []

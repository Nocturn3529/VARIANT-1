"""Exercise rollback account routing with all account actions intercepted."""

import asyncio
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest

import background_tasks
from model_runtime import provider_accounts
from tests.test_ws_oauth_lifecycle import Server, Socket, handlers


@pytest.fixture
def accounts(monkeypatch):
    server, socket = Server(), Socket()
    server.router.clear_oauth = Mock()
    server._oauth_attempts = {}
    tasks, started = [], []

    def intercept(coro, *, name):
        started.append(name)
        if name.endswith("-account-check"):
            task = asyncio.create_task(coro)
            tasks.append(task)
            return task
        coro.close()
        return Mock()

    monkeypatch.setattr(background_tasks, "spawn", intercept)
    invalidate = Mock()
    check = AsyncMock(return_value={"state": "ready"})
    monkeypatch.setattr(provider_accounts, "invalidate_account", invalidate)
    monkeypatch.setattr(provider_accounts, "check_account", check)
    session = SimpleNamespace(view_role="main")

    async def call(kind, provider, **extra):
        msg = {"type": kind, "provider": provider, "request_id": "fixture", **extra}
        await handlers()[kind](server, socket, session, msg)
        await asyncio.gather(*tasks)
        return msg

    return SimpleNamespace(server=server, socket=socket, session=session, check=check, invalidate=invalidate,
                           started=started, call=call)


@pytest.mark.asyncio
@pytest.mark.parametrize("provider,review", [
    ("openai-codex", {"expected_revision": 0}),
    ("xai", {"expected_revision": 7, "expected_policy": "fixture", "personal_use_confirmed": True}),
    ("minimax-oauth", {"expected_revision": None}),
    ("xai", {"accept_key_fallback": False}),
    ("openai-codex", {"approved": False}),
])
@pytest.mark.parametrize("action", ["start", "disconnect"])
async def test_account_reviews_do_not_start_login_or_remove_a_changed_account(accounts, provider, review, action):
    extra = {"open_browser": False} if action == "start" else {}
    await accounts.call(f"cloud:oauth:{action}", provider, **extra, **review)
    assert not accounts.started and not accounts.server._oauth_attempts
    accounts.server.router.clear_oauth.assert_not_called()
    accounts.invalidate.assert_not_called()
    assert not accounts.server.broadcasts
    reply, = accounts.socket.sent
    expected = "cloud:oauth:error" if action == "start" else "cloud:oauth:disconnect:error"
    assert reply["type"] == expected and reply["provider"] == provider
    assert reply["request_id"] == "fixture" and "native host" in reply["error"]


@pytest.mark.asyncio
async def test_refused_disconnect_does_not_cancel_an_existing_attempt(accounts):
    pending = asyncio.get_running_loop().create_future()
    active = {"id": "prior", "task": pending}
    accounts.server._oauth_attempts["openai-codex"] = active
    try:
        await accounts.call("cloud:oauth:disconnect", "openai-codex", expected_revision=1)
        assert not pending.done() and accounts.server._oauth_attempts["openai-codex"] is active
        accounts.server.router.clear_oauth.assert_not_called()
    finally:
        pending.cancel()


@pytest.mark.asyncio
@pytest.mark.parametrize("provider,review", [
    ("google-antigravity-native", {"expected_revision": 7, "expected_client_id": "fixture-client"}),
    ("openai-codex", {"expected_revision": None}),
    ("xai", {"use_saved_key": True}),
    ("lmstudio", {"check_desktop": False}),
    ("lmstudio", {"expected_revision": 5}),
    ("lmstudio", {"check_desktop": True, "use_saved_key": False, "expected_revision": 0}),
    ("lmstudio", {"check_desktop": True, "use_saved_key": True, "expected_revision": True}),
    ("lmstudio", {"check_desktop": True, "expected_client_id": "other"}),
    ("lmstudio", {"check_desktop": True, "use_saved_key": True, "expected_revision": 4, "approved": True}),
    ("hermes", {"check_desktop": True}),
    ("ollama", {"check_desktop": True}),
])
async def test_no_substitute_for_an_unsupported_reviewed_account_check(accounts, provider, review):
    await accounts.call("cloud:provider:check", provider, **review)
    accounts.check.assert_not_called()
    assert not accounts.started and not accounts.server.broadcasts
    reply, = accounts.socket.sent
    assert reply["type"] == "cloud:provider:checked" and reply["request_id"] == "fixture"
    assert reply["provider"] == provider and reply["connection"]["state"] == "unchecked"
    assert reply["connection"]["checked_at"] == 0 and "native host" in reply["connection"]["detail"]


@pytest.mark.asyncio
@pytest.mark.parametrize("provider,fields", [
    ("openai-codex", {}),
    ("hermes", {}),
    ("ollama", {}),
    ("lmstudio", {"check_desktop": True}),
    ("lmstudio", {"check_desktop": True, "expected_revision": 0, "use_saved_key": True}),
])
async def test_legacy_account_checks_and_bound_lmstudio_payloads_reach_their_validator(accounts, provider, fields):
    message = await accounts.call("cloud:provider:check", provider, **fields)
    options = {"review": message} if provider == "lmstudio" else {}
    accounts.check.assert_awaited_once_with(accounts.server.router, provider, **options)
    reply, = accounts.socket.sent
    assert reply["connection"]["state"] == "ready"


@pytest.mark.asyncio
async def test_legacy_login_can_still_be_explicitly_requested(accounts):
    await accounts.call("cloud:oauth:start", "openai-codex", open_browser=False)
    assert accounts.started == ["openai-codex-oauth-login"]
    assert accounts.server._oauth_attempts["openai-codex"]["id"] == "fixture"


@pytest.mark.asyncio
async def test_legacy_disconnect_still_removes_the_selected_account(accounts):
    await accounts.call("cloud:oauth:disconnect", "openai-codex")
    accounts.server.router.clear_oauth.assert_called_once_with("openai-codex")
    accounts.invalidate.assert_called_once_with(accounts.server.router, "openai-codex")
    assert accounts.socket.sent[0]["type"] == "cloud:oauth:disconnected"


@pytest.mark.asyncio
async def test_stale_cancellation_does_not_consume_the_matching_legacy_attempt(accounts):
    pending = asyncio.get_running_loop().create_future()
    active = {"id": "fixture", "task": pending}
    accounts.server._oauth_attempts["openai-codex"] = active
    try:
        await accounts.call("cloud:oauth:cancel", "openai-codex", expected_revision=2)
        assert accounts.socket.sent[0]["cancelled"] is False
        assert not pending.done() and accounts.server._oauth_attempts["openai-codex"] is active
        await accounts.call("cloud:oauth:cancel", "openai-codex")
        assert accounts.socket.sent[1]["cancelled"] is True
        assert pending.cancelled() and not accounts.server._oauth_attempts
    finally:
        pending.cancel()


@pytest.mark.asyncio
@pytest.mark.parametrize("fields", [{}, {"expected_revision": 4, "use_saved_key": True}])
async def test_detached_lmstudio_check_cannot_drop_approval_and_probe_anonymously(accounts, fields):
    accounts.session.view_role = "detached_chat"
    await accounts.call("cloud:provider:check", "lmstudio", check_desktop=True, **fields)
    accounts.check.assert_not_called()
    assert not accounts.started and not accounts.server.broadcasts
    reply, = accounts.socket.sent
    assert reply["connection"]["state"] == "unchecked" and reply["request_id"] == "fixture"


@pytest.mark.asyncio
@pytest.mark.parametrize("action,guard", [
    ("set", {"expected_revision": 7, "base_url": "https://review.invalid/v1"}),
    ("set", {"base_url": "https://review.invalid/v1"}),
    ("set", {"expected_revision": None}),
    ("clear", {"expected_revision": 7}),
    ("clear", {"approved": False}),
])
async def test_foundry_review_never_replaces_or_clears_another_destination(accounts, action, guard):
    router = accounts.server.router
    router.replace_cloud_credential = Mock()
    router.clear_cloud_credentials = Mock()
    fields = {"key": "synthetic-value"} if action == "set" else {}
    await accounts.call(f"cloud:credential:{action}", "azure-foundry", **fields, **guard)
    router.replace_cloud_credential.assert_not_called()
    router.clear_cloud_credentials.assert_not_called()
    assert not accounts.server.broadcasts and not accounts.started
    reply, = accounts.socket.sent
    assert reply["type"] == "cloud:credential:rejected" and reply["operation"] == action
    assert reply["request_id"] == "fixture" and reply["provider"] == "azure-foundry"
    assert "native host" in reply["error"] and "synthetic-value" not in str(reply)


@pytest.mark.asyncio
async def test_unmarked_legacy_credential_set_and_clear_are_unchanged(accounts):
    router = accounts.server.router
    router.replace_cloud_credential = Mock()
    router.clear_cloud_credentials = Mock()
    await accounts.call("cloud:credential:set", "azure-foundry", key="dummy")
    await accounts.call("cloud:credential:clear", "azure-foundry")
    router.replace_cloud_credential.assert_called_once_with("azure-foundry", "dummy")
    router.clear_cloud_credentials.assert_called_once_with("azure-foundry")
    assert [item["type"] for item in accounts.socket.sent] == ["cloud:credential:accepted"] * 2

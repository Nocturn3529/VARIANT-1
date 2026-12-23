"""Personal xAI account controls with disposable sealed records and no provider requests."""

import json
import os
import time
from pathlib import Path

import pytest

from tests.host.test_host import BINARY, ROOT, frame, native_session, running
from tests.host.test_credentials import FIRST, MODEL, SECOND, command, options, safe, selected
from tests.models.test_provider_setup import config, entry
XAI_DEFAULT_SCOPE = "openid profile email offline_access grok-cli:access api:access"
XAI_GROK_CLI_CLIENT_ID = "b1a00492-073a-47ea-816f-4c329264a828"

pytestmark = [
    pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable"),
    pytest.mark.skipif(os.name == "nt", reason="fixture uses a disposable Fernet store"),
]
NAME = "xai"
MODEL_ID = "grok-4.6"
BASE = "https://api.x.ai/v1"
API_KEY = "local-only-fixture-pool-value"
ACCOUNT = "private-account-01"
SCOPE = "private-scope-value"
REVISION = 17
FOREIGN = "external-fixture-only"


@pytest.fixture
def settings(tmp_path, selected):
    from cryptography.fernet import Fernet

    path = Path(selected[MODEL])
    path.parent.mkdir(mode=0o700)
    path.touch(mode=0o600)
    path.write_bytes(Fernet.generate_key())
    store = Fernet(path.read_bytes())

    def seal(text):
        return "fernet:" + store.encrypt(text.encode()).decode()

    account = {
        "client_id": XAI_GROK_CLI_CLIENT_ID, "auth_flow": "pkce", "managed_external": False,
        "token_type": "Bearer", "scope": XAI_DEFAULT_SCOPE + " " + SCOPE, "account_id": ACCOUNT,
        "access_token": seal(FIRST), "refresh_token": seal(SECOND), "expires_at": int(time.time()) + 7200,
    }
    data = json.loads((ROOT / "config/llm_config.default.json").read_bytes())
    data["mode"] = "cloud"
    cloud = data["cloud"]
    cloud.update(provider=NAME, model=MODEL_ID, xai_model=MODEL_ID, xai_credential_policy="subscription_first")
    cloud["credential_revisions"] = {NAME: REVISION}
    cloud["oauth"] = {NAME: account, FOREIGN: {**account, "managed_external": True}}
    cloud["credential_pools"][NAME] = [{
        "id": "fixture-key", "secret": seal(API_KEY), "base_url": BASE,
        "enabled": True, "priority": 0, "status": "ready",
    }]
    cloud["provider_options"][NAME] = {"discover_models": False, "models": [MODEL_ID]}
    matrix = data["action_surface"]["support_matrix"]
    matrix[:] = [row for row in matrix if row["provider"] != NAME]
    for adapter in ("xai.responses", "openai.chat_completions"):
        matrix.append({"profile": "trusted-local.v1", "provider": NAME, "adapter": adapter,
                       "model": MODEL_ID, "status": "qualified"})
    return data


def redacted(value):
    text = json.dumps(safe(value))
    for private in (API_KEY, ACCOUNT, SCOPE, XAI_GROK_CLI_CLIENT_ID, FOREIGN):
        assert private not in text


def install(root, settings):
    path = root / "config/llm_config.json"
    path.parent.mkdir()
    path.write_text(json.dumps(settings))
    return path


def personal(row, status, policy, fallback):
    assert "oauth" in row["auth_methods"]
    assert status["personal_pkce"] is True and status["auth_flow"] == "pkce"
    assert status["policy"] == policy and status["key_after_disconnect"] is fallback


def observe(root, settings, *, detached=False, stale=False):
    path = install(root, settings)
    prior = path.read_bytes()
    with running(root, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            state = config(ws)
            picker = options(ws, chat)
            redacted([state, picker])
            row = entry(state, NAME)
            assert state["credential_revision_by_provider"][NAME] == REVISION
            if detached:
                with host.ws(f"&view_role=detached_chat&view_chat_id={chat}") as other:
                    redacted(frame(other, "hello"))
                    public = config(other)
                    redacted(public)
                    for key in ("oauth_by_provider", "credentials_by_provider", "credential_revision_by_provider"):
                        assert key not in public
            if stale:
                for tag, revision in (("stale", REVISION - 1), ("boolean", True), ("string", str(REVISION))):
                    command(ws, "clear", tag, NAME, rejected=True, expected_revision=revision)
                assert entry(config(ws), NAME) == row
                assert options(ws, chat)["providers"] == picker["providers"]
        host.shutdown()
    assert path.read_bytes() == prior
    redacted((root / "host.log").read_text(errors="replace"))
    groups = [provider for provider in picker["providers"] if provider["id"] == NAME]
    assert len(groups) <= 1
    return row, state["oauth_by_provider"][NAME], groups


def qualified(groups):
    group, = groups
    model, = group["models"]
    assert model["id"] == MODEL_ID and model["selectable"] is True


@pytest.mark.parametrize("expired", [False, True], ids=["valid", "refreshable"])
def test_passive_xai_subscription_status_is_private_and_uses_responses(tmp_path, settings, expired):
    cloud = settings["cloud"]
    if expired:
        cloud["oauth"][NAME]["expires_at"] = 1
    else:
        cloud["credential_pools"].pop(NAME)
    row, status, groups = observe(tmp_path, settings, detached=True)
    personal(row, status, "subscription_first", expired)
    assert row["configured"] and not row["api_key_configured"]
    assert row["auth_style"] == "oauth" and row["api_style"] == status["adapter"] == "xai.responses"
    assert row["base_url"] == BASE and not row["base_url_editable"]
    assert status["stored"] and status["connected"] and not status["managed_external"]
    assert status["usable"] is not expired and status["needs_refresh"] is expired
    assert status["transport"] == "responses" and status["auth_flow"] == "pkce"
    assert not status["scope"]
    qualified(groups)


@pytest.mark.parametrize("replacement", [
    {"expires_at": 1, "refresh_token": ""},
    {"client_id": "different-client"},
    {"provider": "openai-codex"},
    {"auth_flow": "external"},
    {"managed_external": True},
    {"token_type": "Basic"},
    {"access_token": "wrong-envelope", "refresh_token": ""},
    {"expires_at": True},
], ids=["expired", "client", "provider", "flow", "external", "type", "envelope", "expiry"])
def test_invalid_subscription_never_activates_the_stored_key(tmp_path, settings, replacement):
    settings["cloud"]["oauth"][NAME].update(replacement)
    row, status, groups = observe(tmp_path, settings)
    assert not status["connected"] and not status["usable"]
    assert not row["configured"] and not row["api_key_configured"] and not groups
    if not status["stored"]:
        assert "oauth" not in row["auth_methods"]


@pytest.mark.parametrize("policy", ["subscription_only", "invalid-policy"])
def test_missing_subscription_does_not_authorize_a_key_for_this_policy(tmp_path, settings, policy):
    cloud = settings["cloud"]
    cloud["oauth"].pop(NAME)
    cloud["xai_credential_policy"] = policy
    row, status, groups = observe(tmp_path, settings)
    assert not status["stored"] and not status["connected"]
    assert not row["configured"] and not groups
    if policy == "subscription_only":
        personal(row, status, policy, False)
    else:
        assert "oauth" not in row["auth_methods"]


@pytest.mark.parametrize("key", ["authorized", "absent", "disabled"])
def test_explicit_key_only_uses_only_the_enabled_api_key_and_chat_transport(tmp_path, settings, key):
    cloud = settings["cloud"]
    cloud["xai_credential_policy"] = "api_key_only"
    if key == "absent":
        cloud["credential_pools"].pop(NAME)
    elif key == "disabled":
        cloud["credential_pools"][NAME][0]["enabled"] = False
    row, _, groups = observe(tmp_path, settings, stale=key == "authorized")
    assert "oauth" not in row["auth_methods"]
    assert row["auth_style"] == "api_key" and row["api_style"] == "openai.chat_completions"
    assert row["base_url"] == BASE and not row["base_url_editable"]
    expected = key == "authorized"
    assert row["configured"] is expected and row["api_key_configured"] is expected
    if key == "authorized":
        qualified(groups)
    else:
        assert not groups


@pytest.mark.parametrize(("policy", "adapter"), [
    ("subscription_first", "xai.responses"),
    ("api_key_only", "openai.chat_completions"),
])
def test_denied_transport_cannot_borrow_the_other_adapter_qualification(tmp_path, settings, policy, adapter):
    settings["cloud"]["xai_credential_policy"] = policy
    for rule in settings["action_surface"]["support_matrix"]:
        if rule["provider"] == NAME and rule["adapter"] == adapter:
            rule["status"] = "blocked"
    _, _, groups = observe(tmp_path, settings)
    assert not groups


def disconnect(ws, request, payload, *, accepted=False):
    ws.send(json.dumps({"type": "cloud:oauth:disconnect", "provider": NAME, "request_id": request, **payload}))
    expected = "cloud:oauth:disconnected" if accepted else "cloud:oauth:disconnect:error"
    reply = frame(ws, expected, request_id=request)
    redacted(reply)
    assert reply["provider"] == NAME
    if not accepted:
        assert reply["error"]
    return reply


def consent(policy, fallback):
    return {"expected_revision": REVISION, "expected_policy": policy,
            "personal_use_confirmed": True, "accept_key_fallback": fallback}


@pytest.mark.parametrize(("policy", "key", "fallback"), [
    (None, "legacy", True),
    ("subscription_first", "pool", True),
    ("subscription_first", "absent", False),
    ("try_both", "disabled", True),
    ("subscription_only", "pool", False),
])
def test_personal_disconnect_requires_exact_fallback_and_preserves_the_pool(tmp_path, settings, policy, key, fallback):
    cloud = settings["cloud"]
    if policy is None:
        cloud.pop("xai_credential_policy")
        policy = "subscription_first"
    else:
        cloud["xai_credential_policy"] = policy
    if key in {"absent", "legacy"}:
        pool = cloud["credential_pools"].pop(NAME)
        if key == "legacy":
            cloud["keys"][NAME] = pool[0]["secret"]
    elif key == "disabled":
        cloud["credential_pools"][NAME][0]["enabled"] = False
    path = install(tmp_path, settings)
    before = path.read_bytes()
    request = consent(policy, fallback)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            state = config(ws)
            personal(entry(state, NAME), state["oauth_by_provider"][NAME], policy, fallback)
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as other:
                frame(other, "hello")
                other.send(json.dumps({"type": "cloud:oauth:disconnect", "provider": NAME,
                                       "request_id": "pinned", **request}))
                assert frame(other, "error", request_id="pinned")["error"] == "main_deck_required"
            disconnect(ws, "wrong-fallback", {**request, "accept_key_fallback": not fallback})
            assert path.read_bytes() == before
            reply = disconnect(ws, "approved", request, accepted=True)
            assert not reply["status"]["stored"] and not reply["status"]["connected"]
            updated = frame(ws, "config")
            redacted(updated)
            assert updated["credential_revision_by_provider"][NAME] == REVISION + 1
            row, status = entry(updated, NAME), updated["oauth_by_provider"][NAME]
            personal(row, status, policy, fallback)
            assert not status["stored"] and not status["connected"] and not status["usable"]
            providers = [p for p in options(ws, sid)["providers"] if p["id"] == NAME]
            if fallback and key != "disabled":
                assert row["auth_style"] == "api_key" and row["api_style"] == "openai.chat_completions"
                qualified(providers)
            else:
                assert not providers
            disconnect(ws, "approved", request)
        host.shutdown()
    saved = json.loads(path.read_bytes())["cloud"]
    assert saved["credential_revisions"][NAME] == REVISION + 1
    assert saved["oauth"] == {FOREIGN: cloud["oauth"][FOREIGN]}
    assert saved["keys"] == cloud["keys"] and saved["credential_pools"] == cloud["credential_pools"]
    assert saved.get("xai_credential_policy") == cloud.get("xai_credential_policy")
    redacted((tmp_path / "host.log").read_text(errors="replace"))


def test_disconnect_refusals_leave_the_legacy_account_byte_for_byte_intact(tmp_path, settings):
    path = install(tmp_path, settings)
    prior = path.read_bytes()
    request = consent("subscription_first", True)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            for field in request:
                disconnect(ws, "missing-" + field, {name: v for name, v in request.items() if name != field})
            for label, wrong in (
                ("stale", {"expected_revision": REVISION - 1}),
                ("boolean", {"expected_revision": True}),
                ("policy", {"expected_policy": "try_both"}),
                ("confirmation", {"personal_use_confirmed": False}),
                ("malformed", {"personal_use_confirmed": 1}),
                ("key", {"accept_key_fallback": "true"}),
                ("extra", {"open_browser": False}),
            ):
                disconnect(ws, label, {**request, **wrong})
            assert config(ws)["credential_revision_by_provider"][NAME] == REVISION
        host.shutdown()
    assert path.read_bytes() == prior


@pytest.mark.parametrize("owner", ["external", "wrong-provider", "wrong-policy", "invalid"])
def test_only_an_owned_personal_account_can_be_removed(tmp_path, settings, owner):
    cloud = settings["cloud"]
    row = cloud["oauth"][NAME]
    if owner == "external":
        row["managed_external"] = True
    elif owner == "wrong-provider":
        row["provider"] = "openai-codex"
    elif owner == "wrong-policy":
        cloud["xai_credential_policy"] = "api_key_only"
    else:
        row["expires_at"] = "invalid"
    path = install(tmp_path, settings)
    prior = path.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            assert "oauth" not in entry(config(ws), NAME)["auth_methods"]
            disconnect(ws, "refuse", consent(cloud["xai_credential_policy"], True))
        host.shutdown()
    assert path.read_bytes() == prior


def test_malformed_or_unsupported_starts_never_offer_a_sign_in(tmp_path, settings):
    path = install(tmp_path, settings)
    prior = path.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            for provider, request, bad in (
                (NAME, "missing", {}),
                (NAME, "stale", {"expected_revision": REVISION - 1, "personal_use_confirmed": False}),
                (NAME, "malformed", {"expected_revision": True, "accept_key_fallback": True}),
                ("xai-cli", "unsupported", {"expected_revision": REVISION}),
            ):
                ws.send(json.dumps({"type": "cloud:oauth:start", "provider": provider, "request_id": request,
                                    "open_browser": False, "expected_policy": "subscription_first", **bad}))
                reply = frame(ws, "cloud:oauth:error", request_id=request)
                redacted(reply)
                assert reply["error"] and "verification_url" not in reply and "user_code" not in reply
            ws.send(json.dumps({"type": "cloud:oauth:cancel", "provider": NAME, "request_id": "absent"}))
            assert frame(ws, "cloud:oauth:cancelled", request_id="absent")["cancelled"] is False
        host.shutdown()
    assert path.read_bytes() == prior


def test_source_without_a_credential_store_does_not_advertise_personal_login(tmp_path):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            assert "oauth" not in entry(config(ws), NAME)["auth_methods"]
        host.shutdown()

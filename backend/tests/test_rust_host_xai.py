"""Read xAI routing metadata with disposable encrypted records and no provider requests."""

import json
import os
import time
from pathlib import Path

import pytest

from tests.test_rust_host import BINARY, ROOT, frame, native_session, running
from tests.test_rust_host_credentials import FIRST, MODEL, SECOND, command, options, safe, selected
from tests.test_rust_host_provider_setup import config, entry
from xai_oauth import XAI_DEFAULT_SCOPE, XAI_GROK_CLI_CLIENT_ID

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


def observe(root, settings, *, detached=False, stale=False):
    path = root / "config/llm_config.json"
    path.parent.mkdir()
    path.write_text(json.dumps(settings))
    prior = path.read_bytes()
    with running(root, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            state = config(ws)
            picker = options(ws, chat)
            redacted([state, picker])
            row = entry(state, NAME)
            assert "oauth" not in row["auth_methods"]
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


@pytest.mark.parametrize("policy", ["subscription_only", "invalid-policy"])
def test_missing_subscription_does_not_authorize_a_key_for_this_policy(tmp_path, settings, policy):
    cloud = settings["cloud"]
    cloud["oauth"].pop(NAME)
    cloud["xai_credential_policy"] = policy
    row, status, groups = observe(tmp_path, settings)
    assert not status["stored"] and not status["connected"]
    assert not row["configured"] and not groups


@pytest.mark.parametrize("key", ["authorized", "absent", "disabled"])
def test_explicit_key_only_uses_only_the_enabled_api_key_and_chat_transport(tmp_path, settings, key):
    cloud = settings["cloud"]
    cloud["xai_credential_policy"] = "api_key_only"
    if key == "absent":
        cloud["credential_pools"].pop(NAME)
    elif key == "disabled":
        cloud["credential_pools"][NAME][0]["enabled"] = False
    row, _, groups = observe(tmp_path, settings, stale=key == "authorized")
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

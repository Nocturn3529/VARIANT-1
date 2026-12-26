"""Retired Grok sign-ins and independent xAI key controls with disposable sealed records and no provider requests."""

import json
import os
import time
from pathlib import Path

import pytest

from tests.host.test_host import BINARY, ROOT, frame, native_session, running
from tests.host.test_credentials import FIRST, MODEL, SECOND, command, options, safe, selected
from tests.host.test_key_review import apply, draft, offer
from tests.models.test_provider_setup import config, entry
from tests.models.test_provider_recovery import command as recovery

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


def retired(row, status, policy):
    assert row["auth_methods"] == ["oauth"]
    assert "api_key_review" not in row and "personal_pkce" not in status
    assert status["policy"] == policy and status["key_after_disconnect"] is False
    assert status["stored"] and status["disconnect_only"]
    assert not status["connected"] and not status["usable"] and not status["needs_refresh"]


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
def test_passive_xai_subscription_is_private_and_disconnected(tmp_path, settings, expired):
    cloud = settings["cloud"]
    if expired:
        cloud["oauth"][NAME]["expires_at"] = 1
    else:
        cloud["credential_pools"].pop(NAME)
    row, status, groups = observe(tmp_path, settings, detached=True)
    retired(row, status, "subscription_first")
    assert not row["configured"] and not row["api_key_configured"]
    assert row["auth_style"] == "oauth"
    assert row["base_url"] == BASE and not row["base_url_editable"]
    assert not status["scope"] and not groups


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


@pytest.mark.parametrize("policy", ["subscription_only", "subscription_first", "try_both", "invalid-policy"])
def test_missing_subscription_does_not_authorize_a_key_for_this_policy(tmp_path, settings, policy):
    cloud = settings["cloud"]
    cloud["oauth"].pop(NAME)
    cloud["xai_credential_policy"] = policy
    row, status, groups = observe(tmp_path, settings)
    assert not status["stored"] and not status["connected"]
    assert not row["configured"] and not groups
    if policy != "invalid-policy":
        assert row["api_key_review"]["xai_key_only"] and row["auth_methods"] == ["api_key"]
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
    row, status, groups = observe(tmp_path, settings, stale=key == "authorized")
    retired(row, status, "api_key_only")
    assert row["api_style"] == "openai.chat_completions"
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


@pytest.mark.parametrize(("policy", "key"), [
    (None, "legacy"),
    ("subscription_first", "pool"),
    ("subscription_first", "absent"),
    ("try_both", "disabled"),
    ("try_both", "pool"),
    ("subscription_only", "pool"),
    ("api_key_only", "pool"),
])
def test_disconnect_preserves_the_pool_without_switching_billing(tmp_path, settings, policy, key):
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
    request = {"expected_revision": REVISION}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            state = config(ws)
            retired(entry(state, NAME), state["oauth_by_provider"][NAME], policy)
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as other:
                frame(other, "hello")
                other.send(json.dumps({"type": "cloud:oauth:disconnect", "provider": NAME,
                                       "request_id": "pinned", **request}))
                assert frame(other, "error", request_id="pinned")["error"] == "main_deck_required"
            disconnect(ws, "wrong-fallback", {**request, "accept_key_fallback": True})
            assert path.read_bytes() == before
            reply = disconnect(ws, "approved", request, accepted=True)
            assert not reply["status"]["stored"] and not reply["status"]["connected"]
            updated = frame(ws, "config")
            redacted(updated)
            assert updated["credential_revision_by_provider"][NAME] == REVISION + 1
            row, status = entry(updated, NAME), updated["oauth_by_provider"][NAME]
            assert status["key_after_disconnect"] is False and row["auth_methods"] == ["api_key"]
            assert not status["stored"] and not status["connected"] and not status["usable"]
            providers = [p for p in options(ws, sid)["providers"] if p["id"] == NAME]
            if policy == "api_key_only":
                assert row["auth_style"] == "api_key" and row["api_style"] == "openai.chat_completions"
                qualified(providers)
            else:
                assert row["api_key_review"]["xai_key_only"]
                assert not row["api_key_configured"] and not providers
            disconnect(ws, "approved", request)
        host.shutdown()
    saved = json.loads(path.read_bytes())["cloud"]
    assert saved["credential_revisions"][NAME] == REVISION + 1
    assert saved["oauth"] == {FOREIGN: cloud["oauth"][FOREIGN]}
    assert saved["keys"] == cloud["keys"] and saved["credential_pools"] == cloud["credential_pools"]
    assert saved["xai_credential_policy"] == ("api_key_only" if policy == "api_key_only" else "subscription_only")
    redacted((tmp_path / "host.log").read_text(errors="replace"))


def test_disconnect_refusals_leave_the_legacy_account_byte_for_byte_intact(tmp_path, settings):
    path = install(tmp_path, settings)
    prior = path.read_bytes()
    request = {"expected_revision": REVISION}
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
        cloud["xai_credential_policy"] = "unknown"
    else:
        row["expires_at"] = "invalid"
    path = install(tmp_path, settings)
    prior = path.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            assert "oauth" not in entry(config(ws), NAME)["auth_methods"]
            disconnect(ws, "refuse", {"expected_revision": REVISION})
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


@pytest.mark.parametrize("multiple", [True, False])
def test_inactive_pool_requires_isolated_confirmed_replacement_and_fresh_selection(tmp_path, settings, multiple):
    cloud = settings["cloud"]
    if multiple:
        pool = cloud["credential_pools"][NAME]
        pool.append({**pool[0], "id": "second"})
    path = install(tmp_path, settings)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        command(ws, "set", "blocked", NAME, rejected=True, key=FIRST, expected_revision=REVISION)
        disconnect(ws, "remove", {"expected_revision": REVISION}, accepted=True)
        review = offer(frame(ws, "config"), NAME)
        assert review["xai_key_only"] is True and not review["pool_controls"]
        before = path.read_bytes()
        command(ws, "set", "unreviewed", NAME, rejected=True, key=SECOND, expected_revision=REVISION+1)
        for tag, payload in [
            ("unconfirmed", draft(review, provider=NAME, key=SECOND)),
            ("false", draft(review, provider=NAME, key=SECOND, key_mode_confirmed=False)),
            ("add", draft(review, "add", NAME, key=FIRST, key_mode_confirmed=True)),
            ("rename", draft(review, provider=NAME, key=FIRST, local_label="Work", key_mode_confirmed=True)),
            ("enabled", draft(review, "enable", NAME, credential_id="fixture-key", enabled=False)),
            ("stale", dict(draft(review, provider=NAME, key=SECOND, key_mode_confirmed=True), expected_guard="0"*64)),
        ]:
            apply(ws, tag, payload, reject=True)
        assert before == path.read_bytes()
        old = draft(review, provider=NAME, key=SECOND, key_mode_confirmed=True)
        if multiple:
            apply(ws, "multiple", old, reject=True)
            remove = draft(review, "remove", NAME, credential_id="second")
        else:
            remove = draft(review, "clear", NAME)
        apply(ws, "extra", dict(remove, key_mode_confirmed=True), reject=True)
        state = apply(ws, "trim", remove)
        review = offer(state, NAME)
        assert review["xai_key_only"] is True and not entry(state, NAME)["configured"]
        apply(ws, "replay", old, reject=True)
        assert all(g["id"] != NAME for g in options(ws, sid)["providers"])
        state = apply(ws, "replace", draft(review, provider=NAME, key=SECOND, key_mode_confirmed=True))
        redacted(state)
        assert state["oauth_by_provider"][NAME]["policy"] == "api_key_only"
        assert entry(state, NAME)["api_key_configured"] and not offer(state, NAME).get("xai_key_only")
        apply(ws, "ordinary", draft(offer(state, NAME), provider=NAME, key=FIRST, key_mode_confirmed=True), reject=True)
        picker = options(ws, sid)
        assert (picker["default"] or {}).get("provider") != NAME
        dialog = recovery(ws, "edit", "review-routes")
        assert dialog["ok"], dialog
        routes = dialog["result"]
        assert NAME not in routes["explicit_providers"]
        assert all(r["provider"] != NAME for r in routes["choices"])
        blocked = {"mode": "cloud", "provider": NAME, "model": MODEL_ID}
        change = dict(routes["config"], enabled=True, fallback_routes=[blocked])
        assert not recovery(ws, "set", "reject-default", config=change, expected_revision=routes["revision"])["ok"]
        group, = [g for g in picker["providers"] if g["id"] == NAME]
        binding = group["account_binding"]
        assert len(binding) == 64
        for tag, fields, result in (("no", {}, "rejected"), ("bad", {"expected_account_binding":"0"*64}, "rejected"),
                                    ("choose", {"expected_account_binding":binding}, "applied")):
            ws.send(json.dumps(dict(type="mode:set", scope="session", id=sid, request_id=tag, mode="cloud",
                                    provider=NAME, model=MODEL_ID, **fields)))
            assert safe(frame(ws, "session:settings:ack", request_id=tag, session_id=sid))["status"] == result
    saved = json.loads(path.read_bytes())["cloud"]
    assert saved["xai_credential_policy"] == "api_key_per_chat" and NAME not in saved["oauth"]
    assert saved["credential_pools"][NAME][0]["secret"] != cloud["credential_pools"][NAME][0]["secret"]
    redacted((tmp_path / "host.log").read_text(errors="replace"))

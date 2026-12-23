"""Offline Google AI profile, request ownership and legacy-account isolation checks."""

import hashlib
import json
import os
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

import pytest

from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_credentials import FIRST, MODEL, SECOND, command, options, safe, selected
from tests.test_rust_host_provider_setup import config, entry
from tests.test_rust_host_subscription import bootstrap, send


PROVIDER = "google-antigravity-native"
CLIENT = "1234-fixture.apps.googleusercontent.com"
SECRET = "fixture-only-native-client"
CLIENT_FILE = "VARIANT1_RUST_GOOGLE_OAUTH_CLIENT"
LEGACY = "google-antigravity"
NAME = "gemini-fixture"
PROJECT = "acme-fixture"
native = pytest.mark.skipif(not BINARY or os.name == "nt", reason="requires source host and Fernet")


def _source(tmp_path, selected):
    path = tmp_path.resolve() / "client.json"
    path.write_text(json.dumps({"client_id": CLIENT, "client_secret": SECRET}))
    path.chmod(0o600)
    selected[CLIENT_FILE] = str(path)
    return path


def _private(reply):
    text = json.dumps(safe(reply))
    assert all(value not in text for value in [PROJECT, SECRET, "legacy-project", "legacy-token"])
    return reply


def _account(tmp_path, selected):
    from cryptography.fernet import Fernet

    path, settings = bootstrap(tmp_path, selected)
    source = _source(tmp_path, selected)
    store = Fernet(Path(selected[MODEL]).read_bytes())

    def seal(secret):
        return "fernet:" + store.encrypt(secret.encode()).decode()

    row = {
        "provider": PROVIDER, "token_type": "Bearer", "managed_external": False,
        "auth_flow": "authorization_code_pkce", "client_id": CLIENT,
        "scope": "https://www.googleapis.com/auth/cloud-platform",
        "native_login": "ca" * 32, "subject": "bc" * 32, "expires_at": 4102444800,
        "google_project": seal(PROJECT), "access_token": seal(FIRST), "refresh_token": seal(SECOND),
        "workspace_models": [{"id": NAME}],
    }
    client = hashlib.sha256(source.read_bytes()).hexdigest()
    body = json.dumps(row, sort_keys=True, separators=(",", ":"))
    receipt = hashlib.sha256(b"variant1.google.subscription.v1\x00receipt\x00"
                             + client.encode() + b"\x00" + body.encode()).hexdigest()
    row["google_receipt"] = seal(receipt)
    cloud = settings["cloud"]
    cloud["oauth"][PROVIDER] = row
    cloud["oauth"][LEGACY] = {"client_id": "older", "project_id": "legacy-project",
                              "auth_flow": "authorization_code_pkce", "access_token": seal("legacy-token")}
    cloud["credential_revisions"][PROVIDER] = 5
    cloud["fallback_chain"] = [PROVIDER]
    settings["action_surface"] = {"support_matrix": []}
    path.write_text(json.dumps(settings))
    return path, settings, source


def _choose(ws, sid, req, binding=None):
    message = {"type": "mode:set", "scope": "session", "id": sid, "request_id": req,
               "mode": "cloud", "provider": PROVIDER, "model": NAME}
    if binding is not None:
        message["expected_account_binding"] = binding
    ws.send(json.dumps(message))
    return _private(frame(ws, "session:settings:ack", request_id=req, session_id=sid))["status"]


def test_native_google_account_is_opaque_to_python_on_rollback(tmp_path, monkeypatch):
    from llm_router import LLMRouter, LocalEngineError
    from model_runtime.new_chat import new_chat_default

    path = tmp_path / "config.json"
    stored = {"provider": PROVIDER, "access_token": "sealed-access", "refresh_token": "sealed-renew",
              "auth_flow": "authorization_code_pkce", "native_login": "ab" * 32}
    data = {"mode": "local", "cloud": {"oauth": {PROVIDER: stored}, "credential_revisions": {PROVIDER: 4}}}
    path.write_text(json.dumps(data))
    monkeypatch.setenv("GEMINI_API_KEY", "fixture-key-local")
    router = LLMRouter(data, str(tmp_path), config_path=str(path), data_dir=str(tmp_path))
    assert new_chat_default(router)[0].get("provider") != PROVIDER
    for identity in (PROVIDER, "Google_Antigravity_Native"):
        assert router.provider_profile(identity) is None
        assert not router._credential_leases(identity)
        assert not router.has_cloud_key(identity)
        assert not router.has_oauth(identity)
        assert not router.get_oauth_access_token(identity)
        assert router.oauth_status(identity) == {"provider": PROVIDER, "stored": True, "connected": False}
        with pytest.raises(ValueError, match="native host"):
            router.clear_oauth(identity)
        with pytest.raises(ValueError, match="native host"):
            router.set_oauth_tokens(identity, access_token="replace")
        with pytest.raises(ValueError, match="native host"):
            router.replace_cloud_credential(identity, "replace")
    with pytest.raises(LocalEngineError, match="native host"):
        router.push_model_route({"mode": "cloud", "provider": PROVIDER, "model": NAME})
    assert router.save_config() is not False
    saved = json.loads(path.read_bytes())["cloud"]
    assert saved["oauth"][PROVIDER] == stored
    assert saved["credential_revisions"][PROVIDER] == 4


@native
def test_consent_requires_exact_review_and_callback_belongs_to_one_socket(tmp_path, selected):
    source = _source(tmp_path, selected)
    request = {"provider": PROVIDER, "open_browser": False, "expected_client_id": CLIENT,
               "expected_revision": 0, "allow_free_enrollment": False}
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        snapshot = _private(config(ws))
        item = entry(snapshot, PROVIDER)
        status = snapshot["oauth_by_provider"][PROVIDER]
        assert snapshot["credential_revision_by_provider"][PROVIDER] == 0
        assert status["google_pkce"] and not status["stored"]
        assert status["client_id"] == CLIENT and not item["configured"]
        assert item["auth_methods"] == ["oauth"]
        assert item["api_style"] == status["adapter"] == "google_ai.generate_content"
        assert item["base_url"] == "https://daily-cloudcode-pa.googleapis.com"
        for i, override in enumerate([{"expected_revision": 1}, {"open_browser": True}, {"allow_free_enrollment": 1},
                                      {"expected_client_id": "another"}, {"client_secret": SECRET}]):
            send(ws, "start", "error", f"bad-{i}", **{**request, **override})
        send(ws, "start", "error", "no-explicit-choice",
             **{k: v for k, v in request.items() if k != "allow_free_enrollment"})
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as second:
            frame(second, "hello")
            second.send(json.dumps({**request, "type": "cloud:oauth:start", "request_id": "detached"}))
            assert frame(second, "error", request_id="detached")["error"] == "main_deck_required"
        pending = _private(send(ws, "start", "pending", "begin", **request))
        assert pending["auth_flow"] == "authorization_code_pkce" and "user_code" not in pending
        assert 0 < pending["expires_in"] <= 600
        url = urlsplit(pending["verification_url"])
        assert (url.scheme, url.netloc, url.path, url.fragment) == (
            "https", "accounts.google.com", "/o/oauth2/v2/auth", "")
        fields = parse_qs(url.query, strict_parsing=True)
        assert fields["client_id"] == [CLIENT] and fields["code_challenge_method"] == ["S256"]
        assert len(fields) == 9 and fields["state"] != fields["code_challenge"]
        redirect = urlsplit(fields["redirect_uri"][0])
        assert redirect.hostname == "127.0.0.1" and redirect.path == "/oauth-callback"
        with host.ws() as other:
            frame(other, "hello")
            assert not send(other, "cancel", "cancelled", "begin", provider=PROVIDER)["cancelled"]
            send(other, "start", "busy", "busy", **request)
        assert send(ws, "cancel", "cancelled", "begin", provider=PROVIDER)["cancelled"]
        assert not send(ws, "cancel", "cancelled", "begin", provider=PROVIDER)["cancelled"]
        source.write_text(source.read_text().replace(SECRET, "changed-fixture-only"))
        send(ws, "start", "error", "rotated", **request)
        assert PROVIDER not in config(ws)["oauth_by_provider"]
    for path in (tmp_path / "host.log", tmp_path / "config/llm_config.json"):
        saved = path.read_bytes()
        assert all(value.encode() not in saved for value in [fields["state"][0], SECRET, fields["code_challenge"][0]])


@native
def test_signed_account_stays_chat_bound_and_local_disconnect_preserves_legacy(tmp_path, selected):
    path, settings, _ = _account(tmp_path, selected)
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        snapshot = _private(config(ws))
        assert entry(snapshot, PROVIDER)["configured"]
        status = snapshot["oauth_by_provider"][PROVIDER]
        assert status["google_pkce"] and status["usable"] and status["connected"]
        listing = _private(options(ws, sid))
        assert (listing["default"] or {}).get("provider") != PROVIDER
        rows = {row["id"]: row for row in listing["providers"]}
        assert [row["id"] for row in rows[PROVIDER]["models"]] == [NAME]
        binding = rows[PROVIDER]["account_binding"]
        assert len(binding) == 64 and set(binding) <= set("0123456789abcdef")
        assert _choose(ws, sid, "no-binding") == "rejected"
        assert _choose(ws, sid, "forged", "0" * 64) == "rejected"
        assert _choose(ws, sid, "choose", binding) == "applied"
        command(ws, "set", "no-key", PROVIDER, rejected=True, key="fixture")
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as secondary:
            frame(secondary, "hello")
            assert _choose(secondary, sid, "secondary", binding) == "rejected"
    assert path.read_bytes() == before
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        assert _private(options(ws, sid))["current"]["provider"] == PROVIDER
        decision = {"provider": PROVIDER, "expected_revision": 5, "expected_client_id": CLIENT}
        for i, bad in enumerate([{"expected_revision": 0}, {"expected_client_id": "other"}]):
            send(ws, "disconnect", "disconnect:error", f"stale-{i}", **{**decision, **bad})
        _private(send(ws, "disconnect", "disconnected", "disconnect", **decision))
        send(ws, "disconnect", "disconnect:error", "duplicate", **decision)
        assert not entry(config(ws), PROVIDER)["configured"]
    saved = json.loads(path.read_bytes())["cloud"]
    assert PROVIDER not in saved["oauth"]
    assert saved["credential_revisions"][PROVIDER] == 6
    assert saved["oauth"][LEGACY] == settings["cloud"]["oauth"][LEGACY]


@native
@pytest.mark.parametrize("case", ["client", "missing", "mode", "link", "legacy", "project", "model", "receipt"])
def test_passive_failure_cannot_rebind_google_authority(tmp_path, selected, case):
    path, settings, source = _account(tmp_path, selected)
    cloud = settings["cloud"]
    row = cloud["oauth"][PROVIDER]
    if case == "client":
        source.write_text(source.read_text().replace(SECRET, "new-fixture"))
    elif case == "missing":
        selected.pop(CLIENT_FILE)
    elif case == "mode":
        source.chmod(0o644)
    elif case == "link":
        redirect = source.with_suffix(".link")
        redirect.symlink_to(source)
        selected[CLIENT_FILE] = str(redirect)
    elif case == "legacy":
        cloud.setdefault("provider_options", {})[LEGACY] = {"enabled": False}
    elif case == "project":
        row["google_project"] = row["refresh_token"]
    elif case == "model":
        row["workspace_models"].append({"id": "gemini-other"})
    elif case == "receipt":
        row["google_receipt"] = row["access_token"]
    path.write_text(json.dumps(settings))
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        assert all(item["id"] != PROVIDER for item in _private(options(ws, sid))["providers"])
        state = _private(config(ws))
        assert all(item["name"] != PROVIDER or not item["configured"] for item in state["providers"])
        assert _choose(ws, sid, "invalid") == "rejected"
    assert path.read_bytes() == before


@native
def test_replacing_reviewed_client_while_the_picker_is_open_invalidates_selection(tmp_path, selected):
    path, _, source = _account(tmp_path, selected)
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        listed = _private(options(ws, sid))
        binding = next(row["account_binding"] for row in listed["providers"] if row["id"] == PROVIDER)
        source.write_text(source.read_text().replace(SECRET, "changed-while-open"))
        assert _choose(ws, sid, "retired-client", binding) == "rejected"
        after = _private(options(ws, sid))
        assert all(row["id"] != PROVIDER for row in after["providers"])
        assert after["current"] == listed["current"]
    assert path.read_bytes() == before

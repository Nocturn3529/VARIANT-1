"""Retired Antigravity connections permit only local removal, even with a former client file."""

import hashlib
import json
import os
from pathlib import Path

import pytest

from tests.host.test_host import BINARY, ROOT, frame, native_session, running
from tests.host.test_credentials import FIRST, MODEL, SECOND, command, options, safe, selected
from tests.models.test_provider_setup import config, entry
from tests.models.test_subscription import send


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
    assert CLIENT not in text
    assert all(value not in text for value in [PROJECT, SECRET, "legacy-project", "legacy-token"])
    return reply


def _account(tmp_path, selected):
    from cryptography.fernet import Fernet

    key = Path(selected[MODEL])
    key.parent.mkdir(mode=0o700)
    key.touch(mode=0o600)
    key.write_bytes(Fernet.generate_key())
    path = tmp_path / "config/llm_config.json"
    path.parent.mkdir()
    settings = json.loads((ROOT / "config/llm_config.default.json").read_bytes())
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
    cloud["oauth"] = {PROVIDER: row}
    cloud["oauth"][LEGACY] = {"client_id": "older", "project_id": "legacy-project",
                              "auth_flow": "authorization_code_pkce", "access_token": seal("legacy-token")}
    cloud["credential_revisions"] = {PROVIDER: 5}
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


@native
@pytest.mark.parametrize("client", [True, False])
def test_no_enrollment_authority_or_client_login_even_with_previous_configuration(tmp_path, selected, client):
    path, settings, source = _account(tmp_path, selected)
    settings["cloud"]["oauth"].pop(PROVIDER)
    path.write_text(json.dumps(settings))
    if not client:
        selected.pop(CLIENT_FILE)
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        for tag, extra in [
            ("start", {}),
            ("full", {"expected_client_id": CLIENT, "open_browser": False,
                      "allow_free_enrollment": True, "expected_revision": 5}),
        ]:
            reply = _private(send(ws, "start", "error", tag, provider=PROVIDER, **extra))
            assert reply["error"] and "verification_url" not in reply
        source.write_text(source.read_text().replace(SECRET, "changed-client"))
        state = _private(config(ws))
        assert not state["oauth_by_provider"].get(PROVIDER, {}).get("google_pkce")
        assert not any(row["name"] == PROVIDER and row["auth_methods"] for row in state["providers"])
        assert all(g["id"] != PROVIDER for g in _private(options(ws, sid))["providers"])
        assert _choose(ws, sid, "rejected", "0"*64) == "rejected"
    assert before == path.read_bytes()
    _private((tmp_path / "host.log").read_text(errors="replace"))


@native
@pytest.mark.parametrize("client", [True, False])
def test_local_disconnect_preserves_unrelated_connections_and_needs_no_client(tmp_path, selected, client):
    path, settings, _ = _account(tmp_path, selected)
    before = path.read_bytes()
    if not client:
        selected.pop(CLIENT_FILE)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        state = _private(config(ws))
        row = entry(state, PROVIDER)
        assert not row["configured"] and row["auth_methods"] == ["oauth"]
        status = state["oauth_by_provider"][PROVIDER]
        assert status["disconnect_only"] and status["stored"]
        assert not status["connected"] and not status["usable"] and not status["needs_refresh"]
        assert "google_pkce" not in status and "client_id" not in status
        listing = _private(options(ws, sid))
        assert (listing["default"] or {}).get("provider") != PROVIDER
        assert all(item["id"] != PROVIDER for item in listing["providers"])
        assert _choose(ws, sid, "no-binding") == "rejected"
        assert _choose(ws, sid, "forged", "0" * 64) == "rejected"
        command(ws, "set", "no-key", PROVIDER, rejected=True, key="fixture")
        decision = {"provider": PROVIDER, "expected_revision": 5}
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as secondary:
            frame(secondary, "hello")
            secondary.send(json.dumps(dict(type="cloud:oauth:disconnect", request_id="pinned", **decision)))
            assert frame(secondary, "error", request_id="pinned")["error"] == "main_deck_required"
        for i, bad in enumerate([{"expected_revision": 0}, {"expected_client_id": CLIENT},
                                 {"allow_free_enrollment": False}, {"expected_revision": True}]):
            send(ws, "disconnect", "disconnect:error", f"stale-{i}", **{**decision, **bad})
        assert path.read_bytes() == before
        _private(send(ws, "disconnect", "disconnected", "disconnect", **decision))
        send(ws, "disconnect", "disconnect:error", "duplicate", **decision)
        assert not _private(config(ws))["oauth_by_provider"].get(PROVIDER, {}).get("stored")
    saved = json.loads(path.read_bytes())["cloud"]
    assert PROVIDER not in saved["oauth"]
    assert saved["credential_revisions"][PROVIDER] == 6
    assert saved["oauth"][LEGACY] == settings["cloud"]["oauth"][LEGACY]
    _private((tmp_path / "host.log").read_text(errors="replace"))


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
@pytest.mark.parametrize("invalid", [
    {"provider": LEGACY}, {"managed_external": True}, {"auth_flow": "other"},
    {"client_id": "not-a-google-client"}, {"workspace_models": []},
])
def test_google_foreign_or_malformed_row_cannot_be_removed(tmp_path, selected, invalid):
    path, settings, _ = _account(tmp_path, selected)
    settings["cloud"]["oauth"][PROVIDER].update(invalid)
    path.write_text(json.dumps(settings))
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        state = _private(config(ws))
        assert not state["oauth_by_provider"].get(PROVIDER, {}).get("disconnect_only")
        send(ws, "disconnect", "disconnect:error", "no", provider=PROVIDER, expected_revision=5)
    assert path.read_bytes() == before

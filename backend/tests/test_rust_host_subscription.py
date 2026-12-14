"""Operator-only account handling with synthetic encrypted records. No identity-provider calls."""

import json
import os
import time

import pytest

from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_credentials import FIRST, MODEL, SECOND, command, options, safe, selected
from tests.test_rust_host_provider_setup import config, entry


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")
GLOBAL = "minimax-oauth"
REGIONAL = "minimax-oauth-cn"


def send(ws, kind, expected, request, *, provider=GLOBAL, **payload):
    ws.send(json.dumps({"type": f"cloud:oauth:{kind}", "provider": provider,
                        "request_id": request, **payload}))
    received = safe(frame(ws, f"cloud:oauth:{expected}", request_id=request))
    assert received["provider"] == provider
    return received


def bootstrap(tmp_path, selected):
    from pathlib import Path
    from cryptography.fernet import Fernet

    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            state = config(ws)
            for account in (GLOBAL, REGIONAL):
                assert entry(state, account)["auth_methods"] == ["oauth"]
                assert not state["oauth_by_provider"][account]["stored"]
                assert state["credential_revision_by_provider"][account] == 0
        host.shutdown()
    store = Fernet(Path(selected[MODEL]).read_bytes())

    def account(provider):
        return {"provider": provider, "client_id": "78257093-7e40-4613-99e0-527b14b39113",
                "managed_external": False, "auth_flow": "user_code_pkce", "token_type": "Bearer",
                "scope": "group_id profile model.completion", "expires_at": int(time.time()) + 3600,
                "access_token": "fernet:" + store.encrypt(FIRST.encode()).decode(),
                "refresh_token": "fernet:" + store.encrypt(SECOND.encode()).decode()}

    path = tmp_path / "config/llm_config.json"
    data = json.loads(path.read_bytes())
    data["cloud"]["oauth"] = {GLOBAL: account(GLOBAL), REGIONAL: account(REGIONAL)}
    data["cloud"]["credential_revisions"] = {GLOBAL: 4, REGIONAL: 6}
    path.write_text(json.dumps(data))
    return path, data


def test_without_storage_the_two_subscription_rows_are_passive_and_disabled(tmp_path):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            state = config(ws)
            for provider in (GLOBAL, REGIONAL):
                assert entry(state, provider)["auth_methods"] == []
                assert not state["oauth_by_provider"][provider]["connected"]
        host.shutdown()


@pytest.mark.skipif(os.name == "nt", reason="fixture uses a disposable Fernet store")
def test_subscription_disconnect_requires_the_approved_region_owner_and_revision(tmp_path, selected):
    path, original = bootstrap(tmp_path, selected)
    prior = path.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            saved = config(ws)
            ids = {group["id"] for group in options(ws, sid)["providers"]}
            assert {GLOBAL, REGIONAL} <= ids
            for account in (GLOBAL, REGIONAL):
                row = entry(saved, account)
                assert row["configured"] and not row["api_key_configured"]
                assert saved["oauth_by_provider"][account]["usable"]
                assert "oauth" in row["auth_methods"] and "api_key" not in row["auth_methods"]
                command(ws, "add", f"wrong-{account}", provider=account, key=FIRST, rejected=True)
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as other:
                frame(other, "hello")
                assert "oauth_by_provider" not in config(other)
                other.send(json.dumps({"type": "cloud:oauth:disconnect", "request_id": "detached",
                                       "provider": GLOBAL, "expected_revision": 4}))
                assert frame(other, "error", request_id="detached")["error"] == "main_deck_required"
            for request, args in (("missing", {}), ("wrong", {"expected_revision": 3}),
                                  ("bool", {"expected_revision": True}),
                                  ("override", {"expected_revision": 4, "base_url": "https://invalid.invalid"})):
                assert send(ws, "disconnect", "disconnect:error", request, **args)["error"]
            assert send(ws, "cancel", "cancelled", "none")["cancelled"] is False
            assert path.read_bytes() == prior
            reply = send(ws, "disconnect", "disconnected", "remove", expected_revision=4)
            assert not reply["status"]["stored"] and not reply["status"]["connected"]
            updated = safe(frame(ws, "config"))
            assert updated["credential_revision_by_provider"][GLOBAL] == 5
            assert updated["credential_revision_by_provider"][REGIONAL] == 6
            assert updated["oauth_by_provider"][REGIONAL]["usable"]
            assert not updated["oauth_by_provider"][GLOBAL]["usable"]
            assert GLOBAL not in {row["id"] for row in options(ws, sid)["providers"]}
            send(ws, "disconnect", "disconnect:error", "remove", expected_revision=4)
        host.shutdown()
    after = json.loads(path.read_bytes())
    assert after["cloud"]["oauth"] == {REGIONAL: original["cloud"]["oauth"][REGIONAL]}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            assert not config(ws)["oauth_by_provider"][GLOBAL]["stored"]
            send(ws, "disconnect", "disconnect:error", "after-restart", expected_revision=4)
        host.shutdown()


@pytest.mark.skipif(os.name == "nt", reason="fixture uses a disposable Fernet store")
@pytest.mark.parametrize("change", ["override", "external", "misdirected", "mixed"])
def test_incompatible_subscription_authority_never_enters_the_picker(tmp_path, selected, change):
    path, data = bootstrap(tmp_path, selected)
    cloud = data["cloud"]
    if change == "override":
        cloud.setdefault("provider_options", {})[GLOBAL] = {"base_url": "http://127.0.0.1:1"}
    elif change == "external":
        cloud["oauth"][GLOBAL]["managed_external"] = True
    elif change == "misdirected":
        cloud["oauth"][GLOBAL] = cloud["oauth"][REGIONAL]
    else:
        cloud.setdefault("keys", {})[GLOBAL] = cloud["oauth"][REGIONAL]["access_token"]
    path.write_text(json.dumps(data))
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            assert not entry(config(ws), GLOBAL)["auth_methods"]
            ids = {row["id"] for row in options(ws, chat)["providers"]}
            assert GLOBAL not in ids and REGIONAL in ids
            send(ws, "disconnect", "disconnect:error", "denied", expected_revision=4)
        host.shutdown()
    assert path.read_bytes() == before

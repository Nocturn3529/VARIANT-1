"""Operator-only account handling with synthetic encrypted records. No identity-provider calls."""

import json
import os
import time

import pytest

from tests.host.test_host import BINARY, frame, native_session, running
from tests.host.test_credentials import FIRST, MODEL, SECOND, command, options, safe, selected
from tests.models.test_provider_setup import config, entry


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")
GLOBAL = "minimax-oauth"
REGIONAL = "minimax-oauth-cn"
CODEX = "openai-codex"
CHATGPT = "chatgpt"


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
            assert entry(state, CHATGPT)["auth_methods"] == ["oauth"]
            for account in (GLOBAL, REGIONAL, CODEX):
                assert entry(state, account)["auth_methods"] == []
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


def test_without_storage_subscription_rows_are_passive_and_disabled(tmp_path):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            state = config(ws)
            for provider in (GLOBAL, REGIONAL, CODEX):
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
            assert {GLOBAL, REGIONAL}.isdisjoint(ids)
            for account in (GLOBAL, REGIONAL):
                row = entry(saved, account)
                assert not row["configured"] and not row["api_key_configured"]
                assert saved["oauth_by_provider"][account]["disconnect_only"]
                assert not saved["oauth_by_provider"][account]["usable"]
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
            assert updated["oauth_by_provider"][REGIONAL]["disconnect_only"]
            assert not updated["oauth_by_provider"][REGIONAL]["usable"]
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
            assert GLOBAL not in ids and REGIONAL not in ids
            send(ws, "disconnect", "disconnect:error", "denied", expected_revision=4)
        host.shutdown()
    assert path.read_bytes() == before


def codex_fixture(tmp_path, selected):
    path, data = bootstrap(tmp_path, selected)
    cloud = data["cloud"]
    cloud["oauth"][CODEX] = dict(
        cloud["oauth"][GLOBAL], provider=CODEX, client_id="app_EMoamEEZ73f0CkXaXp7hrann",
        auth_flow="device_code", account_id="fixture-account-private", scope="private-scope-value",
    )
    cloud["credential_revisions"][CODEX] = 11
    path.write_text(json.dumps(data))
    return path, data


@pytest.mark.skipif(os.name == "nt", reason="fixture uses a disposable Fernet store")
@pytest.mark.parametrize("expired", [False, True])
def test_codex_device_row_is_private_revision_bound_and_disconnectable(tmp_path, selected, expired):
    path, data = codex_fixture(tmp_path, selected)
    if expired:
        data["cloud"]["oauth"][CODEX]["expires_at"] = 1
        path.write_text(json.dumps(data))
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            state = safe(config(ws))
            row = entry(state, CODEX)
            status = state["oauth_by_provider"][CODEX]
            assert row["auth_methods"] == ["oauth"] and not row["base_url_editable"]
            assert row["base_url"] == "https://chatgpt.com/backend-api/codex"
            assert row["api_style"] == status["adapter"] == "openai_codex.responses"
            assert status["transport"] == "responses" and status["auth_flow"] == "device_code"
            assert status["stored"] and status["disconnect_only"] and status["account_id_present"]
            assert not status["connected"] and not status["usable"] and not status["needs_refresh"]
            assert CODEX not in {group["id"] for group in options(ws, sid)["providers"]}
            assert not status["managed_external"] and not status["scope"]
            assert state["credential_revision_by_provider"][CODEX] == 11
            for private in ("fixture-account-private", "private-scope-value"):
                assert private not in json.dumps([state, options(ws, sid)])
            send(ws, "disconnect", "disconnect:error", "wrong", provider=CODEX, expected_revision=10)
            command(ws, "set", "no-api-key", CODEX, key=FIRST, rejected=True)
            assert path.read_bytes() == before
            reply = send(ws, "disconnect", "disconnected", "release", provider=CODEX, expected_revision=11)
            assert not reply["status"]["connected"]
            state = safe(frame(ws, "config"))
            assert state["credential_revision_by_provider"][CODEX] == 12
            assert not state["oauth_by_provider"][CODEX]["stored"]
            send(ws, "disconnect", "disconnect:error", "release", provider=CODEX, expected_revision=11)
        host.shutdown()
    assert json.loads(path.read_bytes())["cloud"]["oauth"] == {
        key: data["cloud"]["oauth"][key] for key in (GLOBAL, REGIONAL)
    }


@pytest.mark.skipif(os.name == "nt", reason="fixture uses a disposable Fernet store")
@pytest.mark.parametrize("kind", ["cli", "external", "endpoint", "region", "account"])
def test_codex_unowned_or_overridden_rows_are_inert(tmp_path, selected, kind):
    path, data = codex_fixture(tmp_path, selected)
    cloud = data["cloud"]
    if kind == "endpoint":
        cloud.setdefault("provider_options", {})[CODEX] = {"base_url": "http://127.0.0.1:1"}
    else:
        cloud["oauth"][CODEX].update({
            "cli": {"auth_flow": "codex_cli"}, "external": {"managed_external": True},
            "region": {"provider": REGIONAL}, "account": {"account_id": "owner\r\nother"},
        }[kind])
    path.write_text(json.dumps(data))
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            row = entry(safe(config(ws)), CODEX)
            assert not row["auth_methods"] and not row["configured"]
            assert CODEX not in {group["id"] for group in options(ws, sid)["providers"]}
            send(ws, "disconnect", "disconnect:error", "clear", provider=CODEX, expected_revision=11)
        host.shutdown()
    assert path.read_bytes() == before


@pytest.mark.skipif(os.name == "nt", reason="fixture uses a disposable Fernet store")
def test_plan_sign_in_is_an_owner_only_challenge_and_denial_saves_nothing(tmp_path, selected):
    import socket
    from urllib.parse import parse_qs, urlsplit
    from uuid import UUID

    path, _ = bootstrap(tmp_path, selected)
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        start = dict(provider=CHATGPT, expected_revision=0, registration_id="", open_browser=False)
        for index, diff in enumerate([{"registration_id": "0" * 16}, {"expected_revision": 2},
                                      {"open_browser": True}, {"client_id": "other"},
                                      {"redirect_uri": "https://other.invalid/test"}]):
            send(ws, "start", "error", f"bad-{index}", **{**start, **diff})

        def pending(request):
            reply = send(ws, "start", "pending", request, **start)
            assert reply["auth_flow"] == "pkce" and 0 < reply["expires_in"] <= 300
            url = urlsplit(reply["verification_url"])
            assert (url.scheme, url.netloc, url.path) == (
                "https", "auth.openai.com", "/api/accounts/authorize")
            fields = parse_qs(url.query, strict_parsing=True)
            assert all(len(items) == 1 for items in fields.values())
            query = {key: items[0] for key, items in fields.items()}
            assert query["client_id"] == "dynamic_agent_client"
            assert query["agent_name_hint"] == "VARIANT-1"
            assert UUID(query["ext_agent_host_id"]).version == 4
            assert query["code_challenge_method"] == "S256"
            assert "chatgpt.tokens.use.direct" in query["scope"].split()
            assert query["resource"] == "https://api.openai.com/v1"
            assert not {"client_secret", "code_verifier", "id_token_hint"} & query.keys()
            return query

        first = pending("challenge")
        send(ws, "start", "busy", "duplicate", **start)
        with host.ws() as other:
            frame(other, "hello")
            assert not send(other, "cancel", "cancelled", "challenge", provider=CHATGPT)["cancelled"]
        assert send(ws, "cancel", "cancelled", "challenge", provider=CHATGPT)["cancelled"]
        send(ws, "start", "error", "challenge", **start)
        second = pending("deny")
        assert first["ext_agent_host_id"] == second["ext_agent_host_id"]
        for field in ("state", "code_challenge", "nonce"):
            assert first[field] != second[field]
        redirect = urlsplit(second["redirect_uri"])
        assert redirect.scheme == "http" and redirect.netloc == f"127.0.0.1:{redirect.port}"
        assert redirect.path == "/auth/callback" and not redirect.query and not redirect.fragment
        # Exercise only the loopback denial path. No code to exchange and no browser.
        for state, expected in [(first["state"], b"400"), (second["state"], b"200")]:
            with socket.create_connection(("127.0.0.1", redirect.port), timeout=3) as conn:
                conn.sendall((f"GET /auth/callback?error=access_denied&state={state} HTTP/1.1\r\n"
                              f"Host: {redirect.netloc}\r\n\r\n").encode())
                assert conn.recv(1024).startswith(b"HTTP/1.1 " + expected)
        error = safe(frame(ws, "cloud:oauth:error", request_id="deny"))
        assert error["provider"] == CHATGPT and second["state"] not in str(error)
        assert not config(ws)["oauth_by_provider"][CHATGPT]["stored"]
    assert path.read_bytes() == before
    log = (tmp_path / "host.log").read_bytes()
    for query in (first, second):
        assert all(query[key].encode() not in log for key in ("state", "nonce", "code_challenge"))

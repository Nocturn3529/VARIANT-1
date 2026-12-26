"""The native workspace and CLI have separate local account and routing authority."""

import hashlib
from pathlib import Path
import json
import os

import pytest

from tests.host.test_host import BINARY, frame, native_session, running
from tests.host.test_credentials import MODEL as SELECTOR, command, options, safe, selected
from tests.models.test_provider_setup import config, entry
from tests.models.test_subscription import CHATGPT, bootstrap, send


WORKSPACE = "opencode-go-workspace"
MODEL = "kimi-k3.1-pro"
LEGACY = "opencode-go"
native = pytest.mark.skipif(not BINARY or os.name == "nt", reason="requires native host and Fernet")


def _workspace(source):
    return {
        "provider": WORKSPACE, "client_id": "opencode-console-cli",
        "token_type": "Bearer", "auth_flow": "device_code", "managed_external": False,
        "subject": "aa" * 32, "org_id": "private-console-company",
        "native_login": "11" * 32, "access_token": source["access_token"],
        "refresh_token": source["refresh_token"], "expires_at": source["expires_at"],
        "workspace_models": [{"id": MODEL, "context_length": 64000, "reasoning": {
            "supported": True, "effort": ["low", "high"], "default": {"type": "effort", "value": "low"}}}],
    }


def _setup(tmp_path, selected):
    path, data = bootstrap(tmp_path, selected)
    cloud = data["cloud"]
    cloud["oauth"][WORKSPACE] = _workspace(cloud["oauth"]["minimax-oauth"])
    cloud["oauth"][LEGACY] = {"console_profile": "legacy-profile", "console_models": {MODEL: "openai"},
                              "managed_external": True, "auth_flow": "console_cli"}
    cloud["credential_revisions"][WORKSPACE] = 7
    cloud["fallback_chain"] = [WORKSPACE]
    cloud[WORKSPACE + "_model"] = MODEL
    data["action_surface"] = {"support_matrix": []}
    path.write_text(json.dumps(data))
    return path, data


def _choose(ws, sid, request, model=MODEL, binding=None, provider=WORKSPACE):
    message = {"type": "mode:set", "id": sid, "scope": "session", "mode": "cloud",
               "provider": provider, "model": model, "request_id": request}
    if binding is not None:
        message["expected_account_binding"] = binding
    ws.send(json.dumps(message))
    return safe(frame(ws, "session:settings:ack", request_id=request, session_id=sid))


@native
def test_workspace_selection_never_replaces_a_cli_or_discloses_private_identity(tmp_path, selected):
    path, data = _setup(tmp_path, selected)
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        state = safe(config(ws))
        row = entry(state, WORKSPACE)
        status = state["oauth_by_provider"][WORKSPACE]
        assert row["auth_methods"] == ["oauth"] and not row["configured"]
        assert row["base_url"] == "https://opencode.ai/inference/go"
        assert row["api_style"] == status["adapter"] == "opencode.console"
        assert status["disconnect_only"] and not status["connected"] and not status["usable"]
        assert status["auth_flow"] == "device_code" and status["managed_external"] is False
        assert state["credential_revision_by_provider"][WORKSPACE] == 7
        assert all(text not in json.dumps(state) for text in ("private-console-company", "aa" * 32, "legacy-profile"))
        listing = options(ws, sid)
        groups = {item["id"]: item for item in listing["providers"]}
        assert LEGACY not in groups
        assert WORKSPACE not in groups
        assert (listing["default"] or {}).get("provider") != WORKSPACE
        binding = "a" * 64
        assert _choose(ws, sid, "no-key", "not-in-grant", binding)["status"] == "rejected"
        assert _choose(ws, sid, "missing")["status"] == "rejected"
        assert _choose(ws, sid, "explicit", binding=binding)["status"] == "rejected"
        assert (options(ws, sid)["current"] or {}).get("provider") != WORKSPACE
        command(ws, "set", "no-edit", WORKSPACE, rejected=True, key="no-key")
        command(ws, "clear", "no-clear", WORKSPACE, rejected=True)
        send(ws, "disconnect", "disconnect:error", "old", provider=WORKSPACE, expected_revision=5)
        send(ws, "start", "error", "no-web", provider=WORKSPACE, expected_revision=7, open_browser=True)
        send(ws, "start", "error", "bad-revision", provider=WORKSPACE, open_browser=False)
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as secondary:
            frame(secondary, "hello")
            assert _choose(secondary, sid, "detached", binding=binding)["status"] == "rejected"
    assert path.read_bytes() == before
    assert json.loads(before)["cloud"]["oauth"][LEGACY] == data["cloud"]["oauth"][LEGACY]
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        assert (options(ws, sid)["current"] or {}).get("provider") != WORKSPACE
        reply = send(ws, "disconnect", "disconnected", "remove", provider=WORKSPACE, expected_revision=7)
        assert "revoked" not in reply and not reply["status"]["stored"]
    updated = json.loads(path.read_bytes())
    assert WORKSPACE not in updated["cloud"]["oauth"]
    assert updated["cloud"]["oauth"][LEGACY] == data["cloud"]["oauth"][LEGACY]


@native
@pytest.mark.parametrize("conflict", ["wrong", "legacy", "override", "denied", "malformed"])
def test_invalid_workspace_cannot_enter_a_listing(tmp_path, selected, conflict):
    path, settings = _setup(tmp_path, selected)
    cloud = settings["cloud"]
    row = cloud["oauth"][WORKSPACE]
    if conflict == "wrong":
        row["provider"] = LEGACY
    elif conflict == "legacy":
        row["console_profile"] = "not-ours"
    elif conflict == "override":
        cloud.setdefault("provider_options", {})[WORKSPACE] = {"base_url": "http://127.0.0.1:1"}
    elif conflict == "denied":
        settings["action_surface"]["support_matrix"].append({
            "profile": "trusted-local.v1", "provider": WORKSPACE, "model": MODEL, "status": "revoked"})
    else:
        row["workspace_models"][0]["secret"] = "not-a-model-field"
    path.write_text(json.dumps(settings))
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        assert not entry(config(ws), WORKSPACE)["configured"]
        assert all(item["id"] != WORKSPACE for item in options(ws, sid)["providers"])
        assert _choose(ws, sid, "unavailable")["status"] == "rejected"
    assert path.read_bytes() == before


def _effort(ws, sid, req, binding=None):
    payload = {"type": "reasoning:effort:set", "id": sid, "request_id": req, "effort": "high"}
    if binding is not None:
        payload["expected_account_binding"] = binding
    ws.send(json.dumps(payload))
    return safe(frame(ws, "session:settings:ack", request_id=req, session_id=sid))


def _plan(store, subject):
    # A local synthetic grant, sealed with this disposable host's own store.
    # No refresh token means disconnect will never call a provider.
    client = "oaiapp_test"
    digest = hashlib.sha256(b"variant1.chatgpt.registration.v1\0" + client.encode()
                            + b"\0" + subject.encode()).hexdigest()

    def seal(value):
        return "fernet:" + store.encrypt(value.encode()).decode()

    item = {"client_id": client, "subject": subject, "id": digest[:16],
            "proof": seal("variant1.chatgpt.client.v1:" + digest)}
    row = {"provider": CHATGPT, "token_type": "Bearer", "auth_flow": "pkce",
           "scope": "openid offline_access resource.invoke chatgpt.tokens.use.direct",
           "registration_id": digest[:16], "registrations": [item], "managed_external": False,
           "native_login": "11" * 32, "access_token": seal("synthetic-access"),
           "id_token": seal("synthetic-identity"), "refresh_token": "", "expires_at": 4102444800,
           "workspace_models": [{"id": "gpt-example", "label": "GPT Example", "context_length": 64000,
                                 "reasoning": {"supported": True, "effort": ["low", "high"],
                                               "default": {"type": "effort", "value": "low"}}}]}
    fields = [subject, client] + [row[key] for key in (
        "scope", "native_login", "access_token", "refresh_token", "id_token")]
    binding = hashlib.sha256(b"".join(v.encode() + b"\0" for v in fields)
                             + row["expires_at"].to_bytes(8, "big") + b"\0"
                             + json.dumps(row["workspace_models"], sort_keys=True, separators=(",", ":")).encode())
    row["grant_proof"] = seal("variant1.chatgpt.grant.v1:" + binding.hexdigest())
    return row


@native
def test_old_picker_cannot_rebind_account_or_change_reasoning_in_another_chat(tmp_path, selected):
    from cryptography.fernet import Fernet

    path, data = _setup(tmp_path, selected)
    store = Fernet(Path(selected[SELECTOR]).read_bytes())
    data["cloud"]["oauth"][CHATGPT] = _plan(store, "aa" * 32)
    path.write_text(json.dumps(data))

    def choose(ws, sid, request, binding=None):
        return _choose(ws, sid, request, "gpt-example", binding, provider=CHATGPT)

    def read_binding(ws, sid):
        listing = options(ws, sid)
        assert (listing["default"] or {}).get("provider") != CHATGPT
        account = next(row for row in listing["providers"] if row["id"] == CHATGPT)
        assert [model["id"] for model in account["models"]] == ["gpt-example"]
        assert account["models"][0]["context_length"] == 64000
        value = account["account_binding"]
        assert len(value) == 64 and set(value) <= set("0123456789abcdef")
        return value

    with running(tmp_path, mode="native") as host, host.ws() as ws:
        first = native_session(ws)
        previous = read_binding(ws, first)
        assert choose(ws, first, "missing")["status"] == "rejected"
        assert _choose(ws, first, "forged", "gpt-unlisted", previous, CHATGPT)["status"] == "rejected"
        ws.send('{"type":"chat:session:new","request_id":"next"}')
        second = frame(ws, "chat:session")["session"]["id"]
        other = read_binding(ws, second)
        assert previous != other
        assert choose(ws, second, "wrong-chat", previous)["status"] == "rejected"
        chosen = choose(ws, second, "choose", other)
        assert chosen["status"] == "applied" and other not in json.dumps(chosen)
        assert _effort(ws, second, "missing")["status"] == "rejected"
        assert _effort(ws, second, "wrong", previous)["status"] == "rejected"
        assert _effort(ws, second, "high", other)["status"] == "applied"
        current = options(ws, second)["current"]
        assert current["provider"] == CHATGPT and current["reasoning_effort"] == "high"
        assert other not in json.dumps(current)

    data["cloud"]["oauth"][CHATGPT] = _plan(store, "ff" * 32)
    path.write_text(json.dumps(data))
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == second
        fresh = read_binding(ws, second)
        assert fresh != other
        assert choose(ws, second, "old-account", other)["status"] == "rejected"
        assert _effort(ws, second, "fresh-effort", fresh)["status"] == "rejected"
        assert options(ws, second)["current"] == current
        assert choose(ws, second, "after-review", fresh)["status"] == "applied"


@native
def test_plan_disconnect_retains_only_the_issued_registration_for_reauthorization(tmp_path, selected):
    from cryptography.fernet import Fernet
    from urllib.parse import parse_qs, urlsplit

    path, data = _setup(tmp_path, selected)
    account = _plan(Fernet(Path(selected[SELECTOR]).read_bytes()), "aa" * 32)
    data["cloud"]["oauth"][CHATGPT] = account
    path.write_text(json.dumps(data))
    registered = account["registration_id"]
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        state = safe(config(ws))["oauth_by_provider"][CHATGPT]
        assert state["registrations"] == [{"id": registered, "active": True}]
        assert state["stored"] and state["connected"] and state["usable"]
        assert "oaiapp_test" not in str(state)
        send(ws, "disconnect", "disconnect:error", "wrong", provider=CHATGPT, expected_revision=1)
        send(ws, "disconnect", "disconnect:error", "wrong-mode", provider=CHATGPT,
             expected_revision=0, local_removal_only=True)
        result = send(ws, "disconnect", "disconnected", "forget", provider=CHATGPT, expected_revision=0)
        assert result["revoked"] is False  # No refresh token available for remote revocation.
        assert result["status"]["registrations"] == [{"id": registered, "active": False}]
        assert not result["status"]["stored"]
    saved = json.loads(path.read_bytes())["cloud"]
    assert saved["oauth"][CHATGPT] == {"provider": CHATGPT, "registrations": account["registrations"]}
    assert saved["credential_revisions"][CHATGPT] == 1
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        pending = send(ws, "start", "pending", "return", provider=CHATGPT,
                       expected_revision=1, open_browser=False, registration_id=registered)
        fields = parse_qs(urlsplit(pending["verification_url"]).query)
        assert fields["client_id"] == ["oaiapp_test"]
        assert not {"id_token_hint", "login_hint", "agent_name_hint"} & fields.keys()
        assert send(ws, "cancel", "cancelled", "return", provider=CHATGPT)["cancelled"]
    assert json.loads(path.read_bytes())["cloud"] == saved


@native
@pytest.mark.parametrize("damage", ["listing", "proof", "scope", "registration"])
def test_damaged_plan_requires_reviewed_local_removal_without_revocation(tmp_path, selected, damage):
    from cryptography.fernet import Fernet

    path, data = _setup(tmp_path, selected)
    account = _plan(Fernet(Path(selected[SELECTOR]).read_bytes()), "aa" * 32)
    if damage == "listing":
        account["workspace_models"][0]["id"] = "gpt-unverified"
    elif damage == "proof":
        account.pop("grant_proof")
    elif damage == "scope":
        account["scope"] = "openid"
    else:
        account["registrations"][0]["proof"] = account["access_token"]
    data["cloud"]["oauth"][CHATGPT] = account
    path.write_text(json.dumps(data))
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        session = native_session(ws)
        state = safe(config(ws))
        row = entry(state, CHATGPT)
        status = state["oauth_by_provider"][CHATGPT]
        assert row["auth_methods"] == ["oauth"] and not row["configured"]
        assert status["stored"] and not status["connected"] and not status["usable"]
        assert status["local_removal_only"] and status["registrations"] == []
        assert not status["client_id_set"] and not status["account_id_present"]
        assert status["scope"] == "" and status["auth_flow"] == "pkce"
        assert not status["needs_refresh"] and "gpt-unverified" not in json.dumps(state)
        assert all(item["id"] != CHATGPT for item in options(ws, session)["providers"])
        send(ws, "disconnect", "disconnect:error", "altered", provider=CHATGPT, expected_revision=0)
        send(ws, "disconnect", "disconnect:error", "wrong", provider=CHATGPT,
             expected_revision=1, local_removal_only=True)
        assert path.read_bytes() == before
        removed = send(ws, "disconnect", "disconnected", "local-only", provider=CHATGPT,
                       expected_revision=0, local_removal_only=True)
        assert removed["revoked"] is False and not removed["status"]["stored"]
        if damage == "registration":
            assert removed["status"]["registrations"] == []
        else:
            assert removed["status"]["registrations"] == [
                {"id": account["registration_id"], "active": False}]
        fresh = send(ws, "start", "pending", "new", provider=CHATGPT,
                     expected_revision=1, open_browser=False, registration_id="")
        assert "dynamic_agent_client" in fresh["verification_url"]
        assert send(ws, "cancel", "cancelled", "new", provider=CHATGPT)["cancelled"]
    saved = json.loads(path.read_bytes())["cloud"]
    assert saved["credential_revisions"][CHATGPT] == 1
    assert "access_token" not in saved["oauth"].get(CHATGPT, {})
    assert saved["oauth"][WORKSPACE] == data["cloud"]["oauth"][WORKSPACE]

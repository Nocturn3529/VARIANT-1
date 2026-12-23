"""The native workspace and CLI have separate local account and routing authority."""

import copy
import json
import os

import pytest

from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_credentials import command, options, safe, selected
from tests.test_rust_host_provider_setup import config, entry
from tests.test_rust_host_subscription import bootstrap, send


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


def test_python_cannot_borrow_edit_or_fallback_from_a_native_workspace(tmp_path, monkeypatch):
    from llm_router import LLMRouter, LocalEngineError
    from model_runtime.new_chat import new_chat_default

    path = tmp_path / "fixture.json"
    record = _workspace({"access_token": "sealed-test", "refresh_token": "sealed-again",
                         "expires_at": 4_102_444_800})
    cloud = {"oauth": {WORKSPACE: record}, "credential_revisions": {WORKSPACE: 17}}
    data = {"mode": "local", "cloud": copy.deepcopy(cloud)}
    path.write_text(json.dumps(data))
    monkeypatch.setenv("OPENCODE_GO_API_KEY", "isolated-environment-fixture")
    router = LLMRouter(data, str(tmp_path), config_path=str(path), data_dir=str(tmp_path))
    route = {"mode": "cloud", "provider": WORKSPACE, "model": MODEL}
    assert new_chat_default(router)[0].get("provider") != WORKSPACE
    for provider in (WORKSPACE, "OpenCode_Go_Workspace"):
        assert router.provider_profile(provider) is None
        assert router._credential_leases(provider) == []
        assert not router.has_cloud_key(provider)
        assert not router.has_oauth(provider)
        assert not router.get_oauth_access_token(provider)
        assert router.oauth_status(provider) == {"provider": WORKSPACE, "stored": True, "connected": False}
        with pytest.raises(ValueError, match="native host"):
            router.clear_oauth(provider)
        with pytest.raises(ValueError, match="native host"):
            router.set_oauth_tokens(provider, access_token="replace")
        with pytest.raises(ValueError, match="native host"):
            router.replace_cloud_credential(provider, "replace")
        with pytest.raises(ValueError, match="native host"):
            router.clear_cloud_credentials(provider)
    with pytest.raises(LocalEngineError, match="native host"):
        router.push_model_route(route)
    assert router.save_config() is not False
    saved = json.loads(path.read_bytes())["cloud"]
    assert saved["oauth"][WORKSPACE] == record
    assert saved["credential_revisions"][WORKSPACE] == 17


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


def _choose(ws, sid, request, model=MODEL, binding=None):
    message = {"type": "mode:set", "id": sid, "scope": "session", "mode": "cloud",
               "provider": WORKSPACE, "model": model, "request_id": request}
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
        assert row["auth_methods"] == ["oauth"] and row["configured"]
        assert row["base_url"] == "https://opencode.ai/inference/go"
        assert row["api_style"] == status["adapter"] == "opencode.console"
        assert status["console_workspace"] is True and status["connected"] and status["usable"]
        assert status["auth_flow"] == "device_code" and status["managed_external"] is False
        assert state["credential_revision_by_provider"][WORKSPACE] == 7
        assert all(text not in json.dumps(state) for text in ("private-console-company", "aa" * 32, "legacy-profile"))
        listing = options(ws, sid)
        groups = {item["id"]: item for item in listing["providers"]}
        assert LEGACY not in groups
        names = groups[WORKSPACE]["models"]
        assert len(names) == 1 and names[0]["id"] == MODEL and names[0]["context_length"] == 64000
        assert (listing["default"] or {}).get("provider") != WORKSPACE
        binding = groups[WORKSPACE]["account_binding"]
        assert len(binding) == 64 and set(binding) <= set("0123456789abcdef")
        assert _choose(ws, sid, "no-key", "not-in-grant", binding)["status"] == "rejected"
        assert _choose(ws, sid, "missing")["status"] == "rejected"
        chosen = _choose(ws, sid, "explicit", binding=binding)
        assert chosen["status"] == "applied" and binding not in json.dumps(chosen)
        assert options(ws, sid)["current"]["provider"] == WORKSPACE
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
        assert options(ws, sid)["current"]["provider"] == WORKSPACE
    assert path.read_bytes() == before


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


@native
def test_old_picker_cannot_rebind_account_or_change_reasoning_in_another_chat(tmp_path, selected):
    path, data = _setup(tmp_path, selected)

    def read_binding(ws, sid):
        return next(row["account_binding"] for row in options(ws, sid)["providers"] if row["id"] == WORKSPACE)

    with running(tmp_path, mode="native") as host, host.ws() as ws:
        first = native_session(ws)
        previous = read_binding(ws, first)
        ws.send('{"type":"chat:session:new","request_id":"next"}')
        second = frame(ws, "chat:session")["session"]["id"]
        other = read_binding(ws, second)
        assert previous != other
        assert _choose(ws, second, "wrong-chat", binding=previous)["status"] == "rejected"
        assert _choose(ws, second, "choose", binding=other)["status"] == "applied"
        assert _effort(ws, second, "missing")["status"] == "rejected"
        assert _effort(ws, second, "wrong", previous)["status"] == "rejected"
        assert _effort(ws, second, "high", other)["status"] == "applied"
        current = options(ws, second)["current"]
        assert current["reasoning_effort"] == "high"
        assert other not in json.dumps(current)

    data["cloud"]["oauth"][WORKSPACE]["subject"] = "ff" * 32
    path.write_text(json.dumps(data))
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == second
        fresh = read_binding(ws, second)
        assert fresh != other
        assert _choose(ws, second, "old-account", binding=other)["status"] == "rejected"
        assert _effort(ws, second, "fresh-effort", fresh)["status"] == "rejected"
        assert options(ws, second)["current"] == current
        assert _choose(ws, second, "after-review", binding=fresh)["status"] == "applied"

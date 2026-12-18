"""Passive and rejected desktop-provider requests. No helper, discovery or inference traffic."""

import json
from contextlib import contextmanager
from typing import NamedTuple

import pytest

from tests.test_rust_host import BINARY, ROOT, frame, native_session, running, runtime_status
from tests.test_rust_host_credentials import command, options, safe
from tests.test_rust_host_provider_setup import config, entry
from tests.test_rust_host_service_settings import check

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")
PRIVATE = "private-desktop-fixture"


class Desktop(NamedTuple):
    id: str
    name: str
    base: str
    model: str
    unverified: str
    unsupported: str
    untrusted: str


OLLAMA = Desktop("ollama", "Ollama Desktop Cloud", "http://127.0.0.1:11434/v1", "gemma4:31b-cloud",
                 "unverified:cloud", "local:latest", "untrusted.invalid/model-cloud")
HERMES = Desktop("hermes", "Hermes Agent (Nous OAuth)", "http://127.0.0.1:8645/v1", "meituan/longcat-2.5:free",
                 "unverified/model:paid", "meituan/longcat-2.5:latest", "untrusted.invalid/model:free")


@pytest.fixture(params=[OLLAMA, HERMES], ids=lambda helper: helper.id)
def desktop(request):
    return request.param


@contextmanager
def profile(root, desktop, *, model=None, **fields):
    model = model or desktop.model
    path = root / "config/llm_config.json"
    path.parent.mkdir()
    data = json.loads((ROOT / "config/llm_config.default.json").read_bytes())
    data["mode"] = "cloud"
    data["cloud"].update(provider=desktop.id, model=model, **fields)
    data["cloud"][f"{desktop.id}_model"] = model
    path.write_text(json.dumps(data))
    before = path.read_bytes()
    with running(root, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            yield host, ws, sid
        host.shutdown()
    assert path.read_bytes() == before
    assert PRIVATE not in (root / "host.log").read_text(errors="replace")


def passive(ws, sid, desktop, *, enabled=True):
    state = config(ws)
    assert state["provider"] == desktop.id and not state["model_ready"] and not state["has_key"]
    row = entry(state, desktop.id)
    assert row["display_name"] == desktop.name and row["default_model"] == desktop.model
    assert row["custom"] is False and row["origin"] == "builtin"
    assert row["auth_style"] == "desktop" and row["auth_methods"] == []
    assert row["api_style"] == "openai.chat_completions" and row["base_url"] == desktop.base
    assert row["desktop_check"] is enabled and not row["base_url_editable"]
    assert not row["configured"] and not row["api_key_configured"] and row["credential_count"] == 0
    assert row["connection"]["state"] == "unchecked" and row["connection"]["checked_at"] == 0
    for section in ("credentials_by_provider", "credential_revision_by_provider", "oauth_by_provider"):
        assert desktop.id not in state.get(section, {})
    picker = options(ws, sid)
    assert not picker["current"] and not picker["default"]
    assert not {OLLAMA.id, HERMES.id}.intersection(group["id"] for group in picker["providers"])
    assert PRIVATE not in json.dumps([state, picker])
    return row


def unchecked(connection):
    assert connection["state"] == "unchecked" and connection["checked_at"] == 0
    assert PRIVATE not in json.dumps(connection)


def test_desktop_provider_stays_passive_and_legacy_checks_do_not_authorize_discovery(tmp_path, desktop):
    with profile(tmp_path, desktop) as (host, ws, sid):
        row = passive(ws, sid, desktop)
        assert row["model"] == desktop.model
        unchecked(check(ws, desktop.id, "legacy"))
        unchecked(check(ws, desktop.id, "opt-out", check_desktop=False))
        unchecked(check(ws, desktop.id, "string", check_desktop="true"))
        unchecked(check(ws, desktop.id, "number", check_desktop=1))
        command(ws, "list", "no-pool", desktop.id, rejected=True)
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
            frame(detached, "hello")
            public = config(detached)
            assert not public["providers"] and "credentials_by_provider" not in public
            unchecked(check(detached, desktop.id, "pinned"))
            assert desktop.id not in {item["id"] for item in options(detached, sid)["providers"]}
        assert passive(ws, sid, desktop) == row


def test_extra_fields_and_detached_requests_cannot_override_disabled_discovery(tmp_path, desktop):
    disabled = {desktop.id: {"discover_models": False}}
    with profile(tmp_path, desktop, provider_options=disabled) as (host, ws, sid):
        row = passive(ws, sid, desktop, enabled=False)
        for label, extra in (
            ("endpoint", {"base_url": "https://untrusted.invalid/v1"}),
            ("auth", {"api_key": PRIVATE}),
            ("tag", {"model": desktop.model}),
            ("result", {"models": [{"id": desktop.model}], "state": "ready"}),
        ):
            unchecked(check(ws, desktop.id, label, check_desktop=True, **extra))
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
            frame(detached, "hello")
            unchecked(check(detached, desktop.id, "override", check_desktop=True, discover_models=True))
        assert passive(ws, sid, desktop, enabled=False) == row


@pytest.mark.parametrize("tag", ["model", "unverified", "unsupported", "untrusted"])
def test_saved_and_client_reported_tags_cannot_activate_a_route(tmp_path, desktop, tag):
    model = getattr(desktop, tag)
    reported = {"id": model, "name": model, "selectable": True, "discovery": "live",
                "context_length": 32768, "metadata": PRIVATE}
    restricted = {desktop.id: {"enabled": True, "base_url": desktop.base + "/", "discover_models": True,
                               "models": [reported], "synthetic_auth": False}}
    with profile(tmp_path, desktop, model=model, provider_options=restricted) as (_, ws, sid):
        row = passive(ws, sid, desktop)
        assert row["model"] == model
        assert not runtime_status(ws, sid)["mutation_toggle_available"]
        for scope, kind in (("session", "session:settings:ack"), ("default", "mode:ack")):
            ws.send(json.dumps({"type": "mode:set", "scope": scope, "request_id": scope, "id": sid,
                                "mode": "cloud", "provider": desktop.id, "model": model, "models": [reported]}))
            reply = safe(frame(ws, kind, request_id=scope))
            assert reply["status"] == "rejected" and "route" not in reply
            assert PRIVATE not in json.dumps(reply)
        assert passive(ws, sid, desktop) == row


@pytest.mark.parametrize(("section", "value"), [
    ("provider_options", {"base_url": "https://untrusted.invalid/v1"}),
    ("provider_options", {"synthetic_auth": True}),
    ("provider_options", {"enabled": False}),
    ("provider_options", {"profile": {"api_style": "openai.responses"}}),
    ("provider_options", {"headers": {"Authorization": PRIVATE}}),
    ("provider_options", {"models": "bad"}),
    ("keys", PRIVATE),
    ("credential_pools", [{"id": "disabled", "enabled": False, "secret": PRIVATE}]),
    ("credential_pools", {"secret": PRIVATE}),
    ("oauth", {"access_token": PRIVATE}),
], ids=["other-origin", "synthetic-auth", "disabled", "profile", "headers", "bad-tags",
        "host-key", "disabled-key", "invalid-pool", "oauth"])
def test_spoofed_desktop_configuration_stays_unavailable(tmp_path, desktop, section, value):
    with profile(tmp_path, desktop, **{section: {desktop.id: value}}) as (_, ws, sid):
        passive(ws, sid, desktop, enabled=False)


@pytest.mark.parametrize("origin", ["hostname", "other-helper"])
def test_desktop_helper_identity_is_bound_to_the_exact_loopback_url(tmp_path, desktop, origin):
    other = HERMES if desktop == OLLAMA else OLLAMA
    base = desktop.base.replace("127.0.0.1", "localhost") if origin == "hostname" else other.base
    with profile(tmp_path, desktop, provider_options={desktop.id: {"base_url": base}}) as (_, ws, sid):
        passive(ws, sid, desktop, enabled=False)

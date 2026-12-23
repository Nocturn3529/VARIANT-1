"""LM Studio settings and credential fences without contacting a desktop server."""

import json

import pytest

from tests.test_rust_host import BINARY, ROOT, frame, native_session, running
from tests.test_rust_host_credentials import FIRST, SECOND, command, options, safe, selected
from tests.test_rust_host_provider_setup import config, entry
from tests.test_rust_host_service_settings import check

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")
NAME = "lmstudio"
BASE = "http://127.0.0.1:1234/v1"
MODEL = "local-model"
PRIVATE = "private-desktop-fixture"


def install(root, **fields):
    path = root / "config/llm_config.json"
    path.parent.mkdir()
    data = json.loads((ROOT / "config/llm_config.default.json").read_bytes())
    data["mode"] = "cloud"
    data["cloud"].update(provider=NAME, model=MODEL, lmstudio_model=MODEL,
                         credential_revisions={"openai": 8}, **fields)
    data["action_surface"]["support_matrix"].append({
        "profile": "trusted-local.v1", "provider": NAME, "model": MODEL,
        "adapter": "openai.chat_completions", "status": "developer",
    })
    path.write_text(json.dumps(data))
    return path


def unrelated(path):
    data = json.loads(path.read_bytes())
    cloud = data["cloud"]
    for key in ("keys", "credential_pools", "credential_revisions", "pool_strategies", "pool_cursors"):
        rows = cloud.get(key, {})
        rows.pop(NAME, None)
        if not rows:
            cloud.pop(key, None)
    return data


def passive(ws, sid, *, enabled=True, store=False, revision=0, count=0):
    state = config(ws)
    row = entry(state, NAME)
    assert state["provider"] == NAME and not state["model_ready"]
    assert row["display_name"] == "LM Studio" and row["default_model"] == MODEL
    assert row["custom"] is False and row["origin"] == "builtin"
    assert row["api_style"] == "openai.chat_completions" and row["auth_style"] == "desktop"
    assert row["base_url"] == BASE and not row["base_url_editable"]
    assert row["desktop_check"] is enabled and not row["configured"]
    assert row["connection"]["state"] == "unchecked" and row["connection"]["checked_at"] == 0
    assert NAME not in state.get("oauth_by_provider", {})
    if enabled:
        assert row["auth_methods"] == (["api_key"] if store else [])
        assert row["api_key_configured"] is bool(count) and row["credential_count"] == count
    if store:
        assert state["credential_revision_by_provider"][NAME] == revision
        assert len(state["credentials_by_provider"][NAME]) == count
        assert state["credential_revision_by_provider"]["openai"] == 8
        assert not entry(state, "openai")["api_key_configured"]
    picker = options(ws, sid)
    assert not picker["current"] and not picker["default"]
    assert NAME not in {item["id"] for item in picker["providers"]}
    assert PRIVATE not in json.dumps([state, picker])
    return row


def malformed_check(ws, request, **fields):
    if fields.get("check_desktop") is True:
        assert ("expected_revision" in fields) != ("use_saved_key" in fields)
    response = check(ws, NAME, request, **fields)
    assert response["state"] == "unchecked" and response["checked_at"] == 0


def test_lm_studio_without_storage_does_not_activate_saved_or_client_reported_models(tmp_path):
    report = {"id": MODEL, "selectable": True, "discovery": "live", "metadata": PRIVATE}
    path = install(tmp_path, provider_options={NAME: {"base_url": BASE, "models": [report]}})
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            row = passive(ws, sid)
            malformed_check(ws, "legacy")
            malformed_check(ws, "unconfirmed", check_desktop=False)
            malformed_check(ws, "malformed", check_desktop="true")
            ws.send(json.dumps({"type": "mode:set", "request_id": "choose", "scope": "session", "id": sid,
                                "mode": "cloud", "provider": NAME, "model": MODEL, "models": [report]}))
            reply = safe(frame(ws, "session:settings:ack", request_id="choose", session_id=sid))
            assert reply["status"] == "rejected" and "route" not in reply
            assert PRIVATE not in json.dumps(reply)
            assert passive(ws, sid) == row
        host.shutdown()
    assert path.read_bytes() == before


def test_local_key_is_bound_to_one_destination_and_requires_consent_even_after_restart(tmp_path, selected):
    path = install(tmp_path)
    initial = unrelated(path)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            passive(ws, sid, store=True)
            assert not command(ws, "list", "empty", NAME)["items"]
            ack, first, snapshot = command(ws, "add", "first", NAME, expected_revision=0, base_url=BASE, key=FIRST)
            saved, = first["items"]
            assert saved["id"] == ack["credential"]["id"] and saved["base_url"] == BASE
            assert snapshot["credential_revision_by_provider"][NAME] == first["revision"] == 1
            row = passive(ws, sid, store=True, revision=1, count=1)
            malformed_check(ws, "no-agreement", check_desktop=True, expected_revision=1)
            malformed_check(ws, "no-revision", check_desktop=True, use_saved_key=True)
            malformed_check(ws, "no-desktop", use_saved_key=True, expected_revision=1)
            malformed_check(ws, "legacy-with-key")
            assert passive(ws, sid, store=True, revision=1, count=1) == row
            assert command(ws, "list", "independent", "openai")["items"] == []
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
                frame(detached, "hello")
                public = config(detached)
                assert not public["providers"] and "credentials_by_provider" not in public
                command(detached, "list", "pinned-read", NAME, rejected=True)
                command(detached, "clear", "pinned-clear", NAME, expected_revision=1, rejected=True)
                malformed_check(detached, "pinned", check_desktop=True, use_saved_key=True)
            _, second, _ = command(ws, "set", "replace", NAME, expected_revision=1, base_url=BASE, key=SECOND)
            replacement, = second["items"]
            assert replacement["id"] != saved["id"] and replacement["base_url"] == BASE
            assert second["revision"] == 2
        host.shutdown()
    assert unrelated(path) == initial
    record, = json.loads(path.read_bytes())["cloud"]["credential_pools"][NAME]
    assert record["base_url"] == BASE and record["secret"].startswith(("fernet:", "dpapi:"))
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            passive(ws, sid, store=True, revision=2, count=1)
            assert command(ws, "list", "restored", NAME)["items"] == [replacement]
            command(ws, "clear", "stale", NAME, expected_revision=1, rejected=True)
            _, empty, _ = command(ws, "clear", "clear", NAME, expected_revision=2)
            assert empty["revision"] == 3 and not empty["items"]
            passive(ws, sid, store=True, revision=3)
        host.shutdown()
    assert unrelated(path) == initial
    assert not json.loads(path.read_bytes())["cloud"]["credential_pools"].get(NAME)


def test_all_key_changes_require_a_current_revision_and_saves_require_the_exact_url(tmp_path, selected):
    path = install(tmp_path)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            ack, _, _ = command(ws, "add", "seed", NAME, expected_revision=0, key=FIRST, base_url=BASE)
            identity = ack["credential"]["id"]
            before = path.read_bytes()
            for op in ("add", "set"):
                for label, fields in (
                    ("absent", {"expected_revision": 1}),
                    ("alias", {"expected_revision": 1, "base_url": BASE.replace("127.0.0.1", "localhost")}),
                    ("port", {"expected_revision": 1, "base_url": "http://127.0.0.1:8645/v1"}),
                    ("stale", {"expected_revision": 0, "base_url": BASE}),
                    ("boolean", {"expected_revision": True, "base_url": BASE}),
                    ("unversioned", {"base_url": BASE}),
                ):
                    command(ws, op, f"{op}-{label}", NAME, key=SECOND, rejected=True, **fields)
            for op, fields in (
                ("clear", {}),
                ("remove", {"credential_id": identity}),
                ("enable", {"credential_id": identity, "enabled": False}),
                ("priority:set", {"credential_id": identity, "priority": 3}),
                ("strategy:set", {"strategy": "round_robin"}),
            ):
                command(ws, op, f"missing-{op}", NAME, rejected=True, **fields)
            passive(ws, sid, store=True, revision=1, count=1)
        host.shutdown()
    assert path.read_bytes() == before


@pytest.mark.parametrize(("section", "value"), [
    ("provider_options", {"base_url": "https://untrusted.invalid/v1"}),
    ("provider_options", {"base_url": BASE.replace("127.0.0.1", "localhost")}),
    ("provider_options", {"enabled": False}),
    ("provider_options", {"discover_models": False}),
    ("provider_options", {"synthetic_auth": True}),
    ("provider_options", {"headers": {"Authorization": PRIVATE}}),
    ("credential_pools", {"secret": PRIVATE}),
    ("oauth", {"access_token": PRIVATE}),
], ids=["other-origin", "hostname", "disabled", "discovery-off", "synthetic", "headers", "pool", "oauth"])
def test_malformed_or_disabled_lm_studio_settings_cannot_enable_a_check(tmp_path, section, value):
    path = install(tmp_path, **{section: {NAME: value}})
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            passive(ws, native_session(ws), enabled=False)
        host.shutdown()
    assert path.read_bytes() == before

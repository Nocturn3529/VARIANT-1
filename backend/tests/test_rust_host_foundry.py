"""Foundry setup and endpoint ownership over local sockets, with no provider requests."""

import json

import pytest

from tests.test_rust_host import BINARY, ROOT, frame, native_session, running
from tests.test_rust_host_credentials import FIRST, SECOND, command, options, safe, selected
from tests.test_rust_host_provider_setup import config, entry

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")
NAME = "azure-foundry"
BASE = "https://a.example.invalid/openai/v1"
OTHER = "https://b.example.invalid/openai/v1"
MODEL = "deployment-v1"
NEXT = "deployment-v2"
PRIVATE = "private-foundry-fixture"


@pytest.fixture
def settings(tmp_path):
    path = tmp_path / "config/llm_config.json"
    path.parent.mkdir()
    data = json.loads((ROOT / "config/llm_config.default.json").read_bytes())
    data["mode"] = "cloud"
    data["cloud"]["credential_revisions"] = {"openai": 8}
    for model in (MODEL, NEXT):
        data["action_surface"]["support_matrix"].append({
            "profile": "trusted-local.v1", "provider": NAME, "model": model,
            "adapter": "openai.chat_completions", "status": "developer",
        })
    path.write_text(json.dumps(data))
    return path


def inventory(ws, revision, base="", model="", *, storage=True, keyed=False):
    state = config(ws)
    row = entry(state, NAME)
    assert row["display_name"] == "Azure AI Foundry"
    assert row["custom"] is False and row["origin"] == "builtin"
    assert row["foundry_setup"] is True and row["base_url_editable"] is True
    assert row["api_style"] == "openai.chat_completions" and row["auth_style"] == "api_key"
    assert row["auth_methods"] == (["api_key"] if storage and base else [])
    assert row["base_url"] == base and row["model"] == model
    assert row["credential_count"] == int(keyed) and row["api_key_configured"] is keyed
    assert row["configured"] is keyed
    assert state["credential_revision_by_provider"][NAME] == revision
    assert state["credential_revision_by_provider"]["openai"] == 8
    assert not entry(state, "openai")["api_key_configured"]
    assert PRIVATE not in json.dumps(state)
    return row


def proposal(revision=0, base=BASE, model=MODEL):
    return {"provider": NAME, "expected_revision": revision, "approved": True,
            "base_url": base, "model": model}


def save(ws, request, fields, *, accepted=False):
    ws.send(json.dumps({"type": "cloud:foundry:save", "request_id": request, **fields}))
    reply = safe(frame(ws, "cloud:foundry:saved", request_id=request))
    assert reply["ok"] is accepted, reply
    if accepted:
        assert reply["provider"] == NAME and reply["revision"] == fields["expected_revision"] + 1
        assert reply["base_url"] == fields["base_url"] and reply["model"] == fields["model"]
    else:
        assert reply["error"]
        assert not any(marker in json.dumps(reply) for marker in (PRIVATE, "example.invalid", MODEL, NEXT))


def set_key(ws, request, revision, *, key=FIRST, base=BASE):
    _, pool, state = command(ws, "set", request, NAME, key=key, expected_revision=revision, base_url=base)
    item, = pool["items"]
    assert item["base_url"] == base and item["enabled"]
    assert state["credential_revision_by_provider"][NAME] == pool["revision"] == revision + 1
    return item


def test_setup_inventory_without_credential_storage(tmp_path, settings):
    before = settings.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            inventory(ws, 0, storage=False)
        host.shutdown()
    assert settings.read_bytes() == before


def test_endpoint_model_and_key_edits_share_one_durable_revision(tmp_path, settings, selected):
    original = json.loads(settings.read_bytes())
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            inventory(ws, 0)
            command(ws, "set", "unreviewed", NAME, key=FIRST, base_url=BASE, expected_revision=0, rejected=True)
            save(ws, "setup", proposal(), accepted=True)
            inventory(ws, 1, BASE, MODEL)
            save(ws, "edit-model", proposal(1, BASE, NEXT), accepted=True)
            inventory(ws, 2, BASE, NEXT)
            save(ws, "edit-endpoint", proposal(2, OTHER, NEXT), accepted=True)
            inventory(ws, 3, OTHER, NEXT)
            assert NAME not in {item["id"] for item in options(ws, sid)["providers"]}
            item = set_key(ws, "bind", 3, base=OTHER)
            inventory(ws, 4, OTHER, NEXT, keyed=True)
            before = settings.read_bytes()
            save(ws, "cannot-redirect", proposal(4, BASE, NEXT))
            command(ws, "set", "old-destination", NAME, key=SECOND, expected_revision=4,
                    base_url=BASE, rejected=True)
            assert settings.read_bytes() == before
        host.shutdown()
    current = json.loads(settings.read_bytes())
    record, = current["cloud"]["credential_pools"][NAME]
    assert record["secret"].startswith(("fernet:", "dpapi:"))
    assert record["id"] == item["id"] and record["base_url"] == OTHER
    for field in ("provider", "model", "openai_model", "context_windows"):
        assert current["cloud"][field] == original["cloud"][field]
    assert current["action_surface"] == original["action_surface"]
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            inventory(ws, 4, OTHER, NEXT, keyed=True)
            assert command(ws, "list", "reopened", NAME)["items"] == [item]
            command(ws, "clear", "old-approval", NAME, expected_revision=3, rejected=True)
            command(ws, "clear", "approved", NAME, expected_revision=4)
            inventory(ws, 5, OTHER, NEXT)
            save(ws, "new-approval", proposal(5, BASE, MODEL), accepted=True)
            inventory(ws, 6, BASE, MODEL)
        host.shutdown()
    assert not json.loads(settings.read_bytes())["cloud"]["credential_pools"].get(NAME)


def test_only_the_main_owner_with_the_current_revision_can_edit(tmp_path, settings, selected):
    with running(tmp_path, mode="native") as host:
        with host.ws() as owner, host.ws() as stale:
            sid = native_session(owner)
            assert native_session(stale) == sid
            inventory(stale, 0)
            save(owner, "first", proposal(), accepted=True)
            before = settings.read_bytes()
            save(stale, "stale-choice", proposal(0, OTHER, NEXT))
            command(stale, "set", "stale-key", NAME, expected_revision=0, key=FIRST, base_url=BASE, rejected=True)
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
                frame(detached, "hello")
                assert not config(detached)["providers"]
                save(detached, "wrong-owner", proposal(1, OTHER, NEXT))
                command(detached, "set", "detached-key", NAME, expected_revision=1, key=FIRST,
                        base_url=BASE, rejected=True)
            assert settings.read_bytes() == before
            inventory(owner, 1, BASE, MODEL)
        host.shutdown()


@pytest.mark.parametrize("scope", ["session", "default"])
def test_bound_routes_still_protect_the_old_destination_after_clearing_the_key(tmp_path, settings, selected, scope):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            save(ws, "setup", proposal(), accepted=True)
            set_key(ws, "store", 1)
            request = {"type": "mode:set", "request_id": "pin", "scope": scope,
                       "mode": "cloud", "provider": NAME, "model": MODEL}
            if scope == "session":
                request["id"] = sid
            ws.send(json.dumps(request))
            expected = "session:settings:ack" if scope == "session" else "mode:ack"
            ack = safe(frame(ws, expected, request_id="pin"))
            assert ack["status"] == "applied" and ack["route"]["provider"] == NAME, ack
            command(ws, "clear", "clear", NAME, expected_revision=2)
            inventory(ws, 3, BASE, MODEL)
        host.shutdown()
    before = settings.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            save(ws, "rebind", proposal(3, OTHER, MODEL))
            inventory(ws, 3, BASE, MODEL)
        host.shutdown()
    assert settings.read_bytes() == before


def test_save_requires_exact_review_and_rejects_aliases_or_embedded_credentials(tmp_path, settings, selected):
    before = settings.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            fields = proposal()
            for key in fields:
                save(ws, "missing-" + key, {k: v for k, v in fields.items() if k != key})
            for request, invalid in (
                ("alias", {"provider": "azure"}),
                ("legacy-alias", {"provider": "azure-ai-foundry"}),
                ("case", {"provider": "Azure-Foundry"}),
                ("no-consent", {"approved": False}),
                ("non-boolean", {"approved": 1}),
                ("bad-revision", {"expected_revision": False}),
                ("revision-text", {"expected_revision": "0"}),
                ("inject-key", {"key": FIRST}),
                ("inject-auth", {"headers": {"Authorization": PRIVATE}}),
                ("inject-route", {"provider_options": {"base_url": OTHER}}),
                ("empty-model", {"model": ""}),
                ("invalid-model", {"model": "部署"}),
                ("line-break", {"model": MODEL + "\n" + PRIVATE}),
                ("not-text", {"model": {"id": MODEL}}),
            ):
                save(ws, request, {**fields, **invalid})
            inventory(ws, 0)
        host.shutdown()
    assert settings.read_bytes() == before


def test_rejected_destinations_are_neither_saved_nor_reflected(tmp_path, settings, selected):
    before = settings.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            for index, invalid in enumerate((
                "http://a.example.invalid/openai/v1",
                "https://A.example.invalid/openai/v1",
                "https://" + PRIVATE + "@a.example.invalid/openai/v1",
                "https://a.example.invalid/openai%2fv1",
                "https://a.example.invalid/discard/../openai/v1",
                BASE + "?api-key=" + PRIVATE,
                BASE + "#" + PRIVATE,
                BASE + "/",
                " " + BASE,
            )):
                save(ws, f"unsafe-{index}", proposal(base=invalid))
            inventory(ws, 0)
        host.shutdown()
    assert settings.read_bytes() == before


def test_credentials_require_separate_revision_and_exact_reviewed_url(tmp_path, settings, selected):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            save(ws, "setup", proposal(), accepted=True)
            before = settings.read_bytes()
            for request, args in (
                ("missing-base", {"expected_revision": 1}),
                ("missing-revision", {"base_url": BASE}),
                ("wrong-base", {"base_url": OTHER, "expected_revision": 1}),
                ("trailing-slash", {"base_url": BASE + "/", "expected_revision": 1}),
                ("coercion", {"base_url": BASE, "expected_revision": True}),
            ):
                command(ws, "set", request, NAME, key=FIRST, rejected=True, **args)
            assert settings.read_bytes() == before
            set_key(ws, "reviewed", 1)
            prior = settings.read_bytes()
            command(ws, "clear", "unguarded", NAME, rejected=True)
            command(ws, "clear", "stale", NAME, rejected=True, expected_revision=1)
            assert settings.read_bytes() == prior
            inventory(ws, 2, BASE, MODEL, keyed=True)
        host.shutdown()


@pytest.mark.parametrize("recovery", ["fallback", "auxiliary", "legacy"])
def test_recovery_settings_reserve_the_previous_origin(tmp_path, settings, selected, recovery):
    config_doc = json.loads(settings.read_bytes())
    cloud = config_doc["cloud"]
    cloud["provider_options"] = {NAME: {"base_url": BASE}}
    cloud[f"{NAME}_model"] = MODEL
    route = {"mode": "cloud", "provider": NAME, "model": MODEL}
    if recovery == "fallback":
        config_doc["provider_recovery"] = {"fallback_routes": [route]}
    elif recovery == "auxiliary":
        config_doc["provider_recovery"] = {"auxiliary_routes": {"vision": [route]}}
    else:
        cloud["fallback_chain"] = ["azure"]
    settings.write_text(json.dumps(config_doc))
    before = settings.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            inventory(ws, 0, BASE, MODEL)
            save(ws, "reserved", proposal(0, OTHER))
        host.shutdown()
    assert settings.read_bytes() == before


def test_model_only_change_keeps_passive_context_and_key_identity(tmp_path, settings, selected):
    doc = json.loads(settings.read_bytes())
    doc["cloud"]["provider_options"] = {
        NAME: {"base_url": BASE, "context_windows": {MODEL: 65536}, "profile": {}},
    }
    doc["cloud"][f"{NAME}_model"] = MODEL
    settings.write_text(json.dumps(doc))
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            set_key(ws, "bind", 0)
            before = json.loads(settings.read_bytes())
            save(ws, "new-name", proposal(1, BASE, NEXT), accepted=True)
            inventory(ws, 2, BASE, NEXT, keyed=True)
            save(ws, "new-name", proposal(1, BASE, NEXT))
        host.shutdown()
    before["cloud"][f"{NAME}_model"] = NEXT
    before["cloud"]["credential_revisions"][NAME] = 2
    assert json.loads(settings.read_bytes()) == before

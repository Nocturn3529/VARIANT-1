"""Native model setup from a fresh local profile and a loopback-only provider."""

import json

import pytest

from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit
from tests.test_rust_host_credentials import FIRST, command, options, safe, selected
from tests.test_rust_host_endpoints import discovery
from tests.test_rust_host_service_settings import check

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


def config(ws):
    ws.send('{"type":"config:get","request_id":"setup"}')
    message = safe(frame(ws, "config", request_id="setup"))
    assert isinstance(message["mode"], str) and isinstance(message["model_ready"], bool)
    assert isinstance(message["providers"], list)
    return message


def entry(snapshot, name="openai"):
    match, = (item for item in snapshot["providers"] if item["name"] == name)
    return match


def group(ws, chat):
    ws.send(json.dumps({"type": "model:options", "id": chat, "request_id": "picker", "refresh": True}))
    data = safe(frame(ws, "model:options", request_id="picker"))
    return next((p for p in data["providers"] if p["id"] == "openai"), None)


def setup(tmp_path, discovery, *, allowlist=None):
    path = tmp_path / "config/llm_config.json"
    cfg = json.loads(path.read_bytes())
    cfg["cloud"]["openai_model"] = "fixture-first"
    choices = {"base_url": discovery.base, "discover_models": True}
    if allowlist is not None:
        choices["models"] = allowlist
    cfg["cloud"].setdefault("provider_options", {})["openai"] = choices
    for name in ("rack-model", "fixture-first"):
        cfg["action_surface"]["support_matrix"].append({
            "profile": "trusted-local.v1", "provider": "openai", "model": name,
            "adapter": "openai.*", "status": "developer",
        })
    path.write_text(json.dumps(cfg))
    return path


def test_config_inventory_survives_first_open_edits_and_pinned_views(tmp_path, selected):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            original = config(ws)
            assert not original["model_ready"]
            row = entry(original)
            assert row["display_name"] == "OpenAI" and not row["configured"]
            assert "api_key" in row["auth_methods"]
            assert original["credential_revision_by_provider"]["openai"] == 0
            _, items, changed = command(ws, "add", "save", key=FIRST, expected_revision=0)
            assert entry(changed)["api_key_configured"]
            assert changed["credentials_by_provider"]["openai"] == items["items"]
            assert changed["credential_revision_by_provider"]["openai"] == 1
            assert changed["credential_strategy_by_provider"]["openai"] == "priority"
            with host.ws(f"&view_role=detached_chat&view_chat_id={chat}") as pinned:
                frame(pinned, "hello")
                public = config(pinned)
                assert not public["providers"] and "credentials_by_provider" not in public
                assert "custom_endpoints" not in public
            _, _, cleared = command(ws, "clear", "clear", expected_revision=1)
            assert not entry(cleared)["api_key_configured"]
        host.shutdown()


def test_listing_is_explicit_qualified_and_saves_only_the_chosen_model(tmp_path, provider, discovery, selected):
    path = setup(tmp_path, discovery)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            command(ws, "add", "connect", key=FIRST, base_url=discovery.base)
            saved = path.read_bytes()
            assert entry(config(ws))["connection"]["state"] == "saved"
            assert [row["id"] for row in group(ws, chat)["models"]] == ["fixture-first"]
            assert not discovery.calls
            assert check(ws, "openai")["state"] == "ready"
            assert entry(config(ws))["connection"]["state"] == "ready"
            rows = {r["id"]: r for r in group(ws, chat)["models"]}
            assert rows["rack-model"]["selectable"] and rows["fixture-first"]["selectable"]
            assert "β" not in rows or not rows["β"]["selectable"]
            assert len(discovery.calls) == 1 and not discovery.posts and not provider.calls
            assert path.read_bytes() == saved
            ws.send(json.dumps({"type": "mode:set", "scope": "default", "mode": "cloud",
                                "provider": "openai", "model": "rack-model", "request_id": "choose"}))
            assert frame(ws, "mode:ack", request_id="choose")["status"] == "applied"
            update = safe(frame(ws, "config", cloud_model="rack-model"))
            assert entry(update)["configured"]
            assert options(ws, chat)["current"]["provider"] == "custom-fixture"
            assert "β" not in path.read_text()
            ws.send('{"type":"chat:session:new","request_id":"new"}')
            selected_chat = frame(ws, "chat:session")["navigation"]["effective_id"]
            submit(ws, selected_chat, "after-choice", "one local text turn")
            finish(ws, selected_chat, "after-choice")
            assert discovery.posts == ["Bearer " + FIRST]
            assert not provider.calls
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            assert config(ws)["cloud_model"] == "rack-model"
            assert entry(config(ws))["connection"]["state"] == "saved"
            assert options(ws, chat)["default"]["model"] == "rack-model"
            assert len(discovery.calls) == 1
        host.shutdown()


def test_explicit_allowlist_and_newer_check_supersede_an_older_listing(tmp_path, provider, discovery, selected):
    setup(tmp_path, discovery, allowlist=["fixture-first"])
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            command(ws, "add", "connect", key=FIRST, base_url=discovery.base)
            discovery.mode = "held"
            check(ws, "openai", "old", wait=False)
            assert discovery.entered.wait(5)
            discovery.mode = "normal"
            assert check(ws, "openai", "new")["state"] == "ready"
            discovery.release.set()
            assert frame(ws, "cloud:provider:checked", request_id="old")["connection"]["state"] == "unchecked"
            assert entry(config(ws))["connection"]["state"] == "ready"
            assert [row["id"] for row in group(ws, chat)["models"]] == ["fixture-first"]
            command(ws, "clear", "remove")
            assert not group(ws, chat)
            assert entry(config(ws))["connection"]["state"] == "unchecked"
            assert len(discovery.calls) == 2
        host.shutdown()

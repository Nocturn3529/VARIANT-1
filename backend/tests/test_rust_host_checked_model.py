"""Only the owner's explicitly verified model survives a cold host restart."""

import json
import sqlite3
from contextlib import closing

import pytest

from tests.test_rust_host import (
    BINARY, finish, frame, native_session, provider, running, runtime_status, submit, toggle_mutation,
)
from tests.test_rust_host_credentials import FIRST, command, options, safe, selected
from tests.test_rust_host_endpoints import discovery
from tests.test_rust_host_provider_setup import config, entry, group, setup
from tests.test_rust_host_service_settings import check

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


def choose(ws, chat, request, model="rack-model", **kwargs):
    ws.send(json.dumps({"type": "mode:set", "id": chat, "scope": "session", "mode": "cloud",
                        "provider": "openai", "model": model, "request_id": request, **kwargs}))
    return safe(frame(ws, "session:settings:ack", request_id=request, session_id=chat))


def models(ws, chat):
    return [item["id"] for item in group(ws, chat)["models"]]


def admit(ws, discovery):
    sid = native_session(ws)
    command(ws, "add", "connect", key=FIRST, base_url=discovery.base)
    assert check(ws, "openai")["state"] == "ready"
    assert choose(ws, sid, "choose")["status"] == "applied"
    return sid


def test_checked_pick_restores_one_chat_without_another_probe_or_default_change(tmp_path, provider, discovery, selected):
    path = setup(tmp_path, discovery)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            first = admit(ws, discovery)
            ws.send('{"type":"chat:session:new","request_id":"new"}')
            second = frame(ws, "chat:session")["navigation"]["effective_id"]
            assert first != second
        host.shutdown()
    before = path.read_bytes()
    assert b"rack-small" not in before
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == second
            assert entry(config(ws))["connection"]["state"] == "saved"
            assert models(ws, second) == ["fixture-first"]
            assert choose(ws, second, "sibling")["status"] == "rejected"
            assert set(models(ws, first)) == {"fixture-first", "rack-model"}
            assert options(ws, first)["current"]["model"] == "rack-model"
            assert options(ws, first)["default"]["provider"] == "custom-fixture"
            ws.send(json.dumps({"type": "chat:session:switch", "id": first, "request_id": "switch"}))
            assert frame(ws, "chat:session")["session"]["id"] == first
            submit(ws, first, "restored", "only this fixture")
            finish(ws, first, "restored")
            assert models(ws, second) == ["fixture-first"]
            assert len(discovery.calls) == 1 and discovery.posts == ["Bearer " + FIRST]
            assert not provider.calls
            assert path.read_bytes() == before
        host.shutdown()


def test_checked_model_mutation_controls_require_the_owners_valid_receipt(tmp_path, provider, discovery, selected):
    path = setup(tmp_path, discovery)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            owner = admit(ws, discovery)
            assert runtime_status(ws, owner)["mutation_toggle_available"]
            ws.send('{"type":"chat:session:new","request_id":"sibling"}')
            sibling = frame(ws, "chat:session")["navigation"]["effective_id"]
            assert sibling != owner
        host.shutdown()
    before = path.read_bytes()
    database = tmp_path / "data/conversations/conversations.sqlite3"
    with closing(sqlite3.connect(database)) as db, db:
        route, receipt = db.execute(
            "SELECT state_json -> '$.model_route', json_extract(state_json, '$._checked_model_v1') "
            "FROM conversation_session_state WHERE runtime_chat_id=?", (owner,)
        ).fetchone()
        assert json.loads(route)["model"] == "rack-model" and receipt
        assert db.execute(
            "UPDATE conversation_session_state SET state_json=json_set(state_json, "
            "'$.model_route', json(?), '$._checked_model_v1', ?) WHERE runtime_chat_id=?",
            (route, receipt, sibling),
        ).rowcount == 1
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sibling
            state = safe(runtime_status(ws, owner))
            assert state["mutation_toggle_available"] and not state["mutation_enabled"], state
            enabled = safe(toggle_mutation(ws, owner, True, 0, "done"))
            assert enabled["effective_enabled"] and enabled["authority_revision"] == 1
            assert runtime_status(ws, owner)["mutation_effective_enabled"]
            other = safe(runtime_status(ws, sibling))
            assert not other["mutation_toggle_available"] and not other["mutation_effective_enabled"]
            assert "supported model" in toggle_mutation(ws, sibling, True, 0, "rejected")["error"]
            assert runtime_status(ws, sibling)["mutation_authority_revision"] == 0
            assert options(ws, sibling)["default"]["provider"] == "custom-fixture"
            assert models(ws, sibling) == ["fixture-first"]
        host.shutdown()
    encoded, tag = receipt.split(".")
    broken = encoded + "." + ("A" if tag[0] != "A" else "B") + tag[1:]
    with closing(sqlite3.connect(database)) as db, db:
        assert db.execute(
            "UPDATE conversation_session_state SET state_json=json_set(state_json, '$._checked_model_v1', ?) "
            "WHERE runtime_chat_id=? AND json_extract(state_json, '$._checked_model_v1')=?",
            (broken, owner, receipt),
        ).rowcount == 1
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sibling
            state = safe(runtime_status(ws, owner))
            assert state["mutation_enabled"] and not state["mutation_effective_enabled"], state
            assert not toggle_mutation(ws, owner, False, 1, "done")["enabled"]
            assert not runtime_status(ws, owner)["mutation_toggle_available"]
            assert "supported model" in toggle_mutation(ws, owner, True, 2, "rejected")["error"]
            assert path.read_bytes() == before
            assert len(discovery.calls) == 1 and not discovery.posts and not provider.calls
        host.shutdown()


@pytest.mark.parametrize("change", ["revision", "endpoint", "allowlist", "support", "disabled"])
def test_changed_authority_drops_restoration_without_probe(tmp_path, provider, discovery, selected, change):
    path = setup(tmp_path, discovery)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = admit(ws, discovery)
        host.shutdown()
    data = json.loads(path.read_bytes())
    cloud = data["cloud"]
    opts = cloud["provider_options"]["openai"]
    if change == "revision":
        cloud["credential_revisions"]["openai"] += 1
    elif change == "endpoint":
        opts["base_url"] = discovery.base + "/changed"
    elif change == "allowlist":
        opts["models"] = ["fixture-first"]
    elif change == "support":
        data["action_surface"]["support_matrix"] = [
            row for row in data["action_surface"]["support_matrix"] if row.get("model") != "rack-model"]
    else:
        opts["discover_models"] = False
    path.write_text(json.dumps(data))
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            shown = group(ws, sid)
            assert not shown or all(item["id"] != "rack-model" for item in shown["models"])
            assert not runtime_status(ws, sid)["mutation_toggle_available"]
            assert choose(ws, sid, "stale")["status"] == "rejected"
            assert len(discovery.calls) == 1 and not discovery.posts and not provider.calls
        host.shutdown()


def test_recheck_removes_unavailable_rows_and_malformed_scope_is_correlated(tmp_path, provider, discovery, selected):
    setup(tmp_path, discovery)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = admit(ws, discovery)
            discovery.mode = "refused"
            assert check(ws, "openai", "again")["state"] == "unavailable"
            assert models(ws, chat) == ["fixture-first"]
            assert choose(ws, chat, "second")["status"] == "rejected"
            assert len(discovery.calls) == 2 and not discovery.posts
            ws.send('{"type":"model:options","id":"absent","request_id":"missing"}')
            reply = frame(ws, "model:options:error", session_id="absent", request_id="missing")
            assert reply["error"] and "providers" not in reply
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == chat
            assert models(ws, chat) == ["fixture-first"]
            assert choose(ws, chat, "still-revoked")["status"] == "rejected"
            assert len(discovery.calls) == 2 and not discovery.posts
        host.shutdown()

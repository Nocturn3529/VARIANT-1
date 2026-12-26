"""Manual recovery editing on temporary profiles with a loopback-only catalog."""

import json
import re

import pytest

from tests.host.test_host import BINARY, frame, native_session, provider, running
from tests.models.test_provider_recovery import (
    BACKUP, HIDDEN, PRIMARY, command, config_file, get, save, snapshot,
)
from tests.host.test_windows import moved, open_window, pinned, read

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")
LOCAL = {"mode": "local", "provider": "local", "model": "unavailable.gguf"}
OLD = {"mode": "cloud", "provider": "custom-decommissioned", "model": "previous", "reasoning_enabled": False}


def edit(ws, request="edit"):
    data = command(ws, "edit", request)
    assert data["ok"], data
    result = data["result"]
    assert re.fullmatch("[0-9a-f]{32}", result["edit_id"])
    assert result["valid_ms"] == 300000
    assert result["python_reapproval_required"] is True
    assert result["capabilities"] == {
        "automatic_retry": False, "automatic_reroute": False, "manual_offers": True,
        "auxiliary_dispatch": False, "confirmation_required": True,
    }
    assert result["profiles"] == ["internal_json", "internal_prose", "vision"]
    assert result["choices_truncated"] is False
    assert {row["model"] for row in result["choices"] if row["provider"] == PRIMARY["provider"]} == {"test-A", "test-B"}
    choices = set()
    for row in result["choices"]:
        assert set(row) == {"mode", "provider", "model", "reasoning_efforts", "reasoning_toggle"}
        assert row["mode"] == "cloud" and row["provider"] not in {"google-antigravity-native", "opencode-go-workspace"}
        assert type(row["reasoning_toggle"]) is bool
        assert len(row["reasoning_efforts"]) == len(set(row["reasoning_efforts"])) <= 16
        choices.add((row["provider"], row["model"]))
    assert len(choices) == len(result["choices"]) <= 2048
    return result


def draft(review):
    return {**review["config"], "enabled": True, "fallback_routes": [BACKUP], "max_wait_seconds": 17}


def decide(ws, review, request="choose", reject=False, **overrides):
    fields = {"edit_id": review["edit_id"], "expected_revision": review["revision"], "approved": True, **overrides}
    if fields["approved"] is True:
        fields.setdefault("config", draft(review))
    reply = command(ws, "confirm", request, **fields)
    if reject:
        assert not reply["ok"] and "result" not in reply
        assert reply["error"]["code"] in {"invalid_routing_setting", "revision_conflict", "main_deck_required"}
        return reply["error"]["code"]
    assert reply["ok"], reply
    result = reply["result"]
    stamp = {"edit_id": review["edit_id"], "previous_revision": review["revision"]}
    if fields["approved"]:
        assert result == {**stamp, "status": "saved", "python_reapproval_required": True,
                          **snapshot(fields["config"]), "capabilities": review["capabilities"]}
    else:
        assert result == {**stamp, "status": "declined"}
    return result


def test_editor_refuses_lossy_or_unsupported_changes_without_reusing_proof(tmp_path, provider):
    path = config_file(tmp_path)
    previous = json.loads(path.read_bytes())
    previous["provider_recovery"] = {"enabled": False, "fallback_routes": [OLD],
                                     "auxiliary_routes": {"internal_json": []}}
    path.write_text(json.dumps(previous))
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            fields = draft(edit(ws))
            for i, invalid in enumerate((
                {"edit_id": "e" * 32}, {"expected_revision": "0" * 64}, {"approved": 1}, {"approved": "yes"},
                {"approved": False, "config": fields}, {"scope": "global"}, {"config": {"enabled": True}},
                {"config": {**fields, "auxiliary_routes": {}}}, {"config": {**fields, "max_wait_seconds": 601}},
                {"config": {**fields, "max_attempts": True}}, {"config": {**fields, "key": HIDDEN}},
                {"config": {**fields, "auxiliary_routes": {"internal_json": [OLD]}}},
                *({"config": {**fields, "fallback_routes": rows}} for rows in (
                    [BACKUP] * 2, [LOCAL], [dict(OLD, reasoning_enabled=True)], [dict(BACKUP, model="test-D")],
                    [dict(BACKUP, model=" test-B ")], [dict(BACKUP, model=HIDDEN)], [dict(BACKUP, mode="local")],
                    [dict(BACKUP, reasoning_effort="unsupported")], [dict(BACKUP, account_id=HIDDEN)],
                    [dict(BACKUP, reasoning_enabled=False)], [dict(BACKUP, model="test-\u202eB")],
                )),
            )):
                review = edit(ws, f"read-{i}")
                decide(ws, review, reject=True, **invalid)
                decide(ws, review, "replayed", reject=True)
            for extra in ({"review": {}}, {"approved": False}, {"edit_id": None}, {"review_id": ""}):
                response = command(ws, "set", "old", expected_revision=review["revision"], config=fields, **extra)
                assert not response["ok"] and response["error"]["code"] == "invalid_routing_setting"
            assert not command(ws, "edit", "wrong", approved=True)["ok"]
        host.shutdown()
    assert path.read_bytes() == before and not provider.calls


def test_recovery_edit_belongs_to_one_regular_main_window_and_its_current_view(tmp_path, provider):
    path = config_file(tmp_path)
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as other:
            chat = native_session(ws)
            assert native_session(other) == chat
            review = edit(ws)
            decide(other, review, reject=True)
            with host.ws(pinned(chat)) as detached:
                frame(detached, "hello", provider_recovery_edit=False)
                read(detached, chat, False)
                assert not command(detached, "edit")["ok"]
                decide(detached, review, reject=True)
            with host.ws(pinned(chat, view_handoff=1)) as detached:
                key = open_window(detached, chat)
                moved(ws, detached, chat, key)
                assert not command(other, "edit")["ok"]
                moved(detached, ws, chat, key, "return", "docked")
                read(ws, chat, True)
                decide(ws, review, reject=True)
            old = edit(ws)
            get(ws)
            decide(ws, old, reject=True)
            old = edit(ws)
            newer = edit(ws, "newer")
            decide(ws, old, reject=True)
            decide(ws, newer, reject=True)
            old = edit(ws)
            ws.send('{"type":"chat:session:new","request_id":"next"}')
            assert frame(ws, "chat:session")["session"]["id"] != chat
            read(ws, chat, True)
            decide(ws, old, reject=True)
            pending = edit(ws)
        with host.ws() as again:
            native_session(again)
            decide(again, pending, reject=True)
        host.shutdown()
    with running(tmp_path, mode="native-trial") as host:
        with host.ws() as ws:
            frame(ws, "hello", provider_recovery_edit=False)
            assert not command(ws, "edit")["ok"]
            decide(ws, pending, reject=True)
            assert get(ws)["config"]["enabled"] is False
        host.shutdown()
    assert path.read_bytes() == before and not provider.calls


def test_recovery_review_rechecks_authority_and_catalog_even_with_identical_policy(tmp_path, provider):
    path = config_file(tmp_path)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as other:
            native_session(ws)
            native_session(other)
            trial = edit(ws)
            save(other, {"max_attempts": 12})
            original = save(other, trial["config"])
            assert original["revision"] == trial["revision"]
            assert decide(ws, trial, reject=True) == "revision_conflict"
            initial = path.read_bytes()
            for change in ("authority", "account", "destination", "legacy"):
                pending = edit(ws)
                data = json.loads(initial)
                if change == "authority":
                    data["provider_recovery_authority"] = HIDDEN
                elif change == "account":
                    data["cloud"]["credential_revisions"] = {"custom-fixture": 12}
                elif change == "destination":
                    data["cloud"]["custom_endpoints"][0]["base_url"] += "/other"
                else:
                    data["cloud"]["fallback_chain_authority"] = HIDDEN
                path.write_text(json.dumps(data))
                changed = path.read_bytes()
                assert decide(ws, pending, reject=True) == "revision_conflict"
                assert path.read_bytes() == changed
                path.write_bytes(initial)
            pending = edit(ws)
            data = json.loads(initial)
            data["unrelated"] = HIDDEN
            path.write_text(json.dumps(data))
            decide(ws, pending)
            assert json.loads(path.read_bytes())["unrelated"] == HIDDEN
        host.shutdown()
    assert not provider.calls


def test_no_edit_snapshot_for_an_incomplete_or_redacted_source(tmp_path, provider):
    path = config_file(tmp_path)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            data = json.loads(path.read_bytes())
            for raw in (
                {"fallback_routes": [BACKUP, BACKUP]},
                {"fallback_routes": [dict(BACKUP, model=" test-B")]},
                {"fallback_routes": [dict(BACKUP, model="test-\u200bB")]},
                {"fallback_routes": [dict(BACKUP, model="[credential redacted]")]},
                {"fallback_routes": [dict(BACKUP, model="sk-" + HIDDEN)]},
                {"fallback_routes": [dict(BACKUP, reason=HIDDEN)]},
                {"auxiliary_routes": {"unsupported": []}},
            ):
                path.write_text(json.dumps({**data, "provider_recovery": raw}))
                original = path.read_bytes()
                response = command(ws, "edit", "invalid")
                assert response["ok"] is False and "result" not in response
                assert path.read_bytes() == original
        host.shutdown()
    assert not provider.calls


def test_explicit_model_ids_require_a_current_provider_and_approval(tmp_path, provider):
    path = config_file(tmp_path)
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        data = edit(ws)
        assert "local" in data["explicit_providers"]
        assert PRIMARY["provider"] in data["explicit_providers"]
        policy = {**draft(data), "fallback_routes": [LOCAL, {**PRIMARY, "model": "team/model-v2"}]}
        decide(ws, data, config=policy, reject=True)
        for row in [{**LOCAL, "model": "../x"}, {**PRIMARY, "provider": "custom-unknown"}]:
            decide(ws, edit(ws), config={**policy, "fallback_routes": [row]}, allow_explicit=True, reject=True)
        assert before == path.read_bytes()
        decide(ws, edit(ws), config=policy, allow_explicit=True)
        assert not provider.calls

"""Reviewed built-in credential changes, with local synthetic secrets only."""

import json
import re

import pytest

from tests.host.test_host import BINARY, frame, native_session, running
from tests.host.test_credentials import FIRST, PROVISION, SECOND, command, options, safe, selected


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
BASE = "https://api.openai.com/v1"


def config(ws):
    ws.send('{"type":"config:get","request_id":"inspect"}')
    return safe(frame(ws, "config", request_id="inspect"))


def offer(snapshot, provider="openai"):
    row, = (r for r in snapshot["providers"] if r["name"] == provider)
    review = row["api_key_review"]
    assert review["base_url"] == row["base_url"] and row["origin"] == "builtin"
    assert row["auth_style"] == "api_key" and "api_key" in row["auth_methods"]
    assert not row["custom"] and not row["base_url_editable"]
    assert review["count"] == row["credential_count"] == len(snapshot["credentials_by_provider"][provider])
    assert review["revision"] == snapshot["credential_revision_by_provider"][provider]
    assert re.fullmatch("[0-9a-f]{64}", review["guard"])
    return review


def draft(review, op="set", provider="openai", **payload):
    return dict(type="cloud:credential:apply", provider=provider, operation=op, approved=True,
                expected_guard=review["guard"], expected_revision=review["revision"],
                base_url=review["base_url"], **payload)


def apply(ws, request_id, msg, *, reject=False):
    ws.send(json.dumps(dict(msg, request_id=request_id)))
    if reject:
        rejected = safe(frame(ws, "cloud:credential:rejected", request_id=request_id))
        assert rejected["error"]
        return
    ack = safe(frame(ws, "cloud:credential:accepted", request_id=request_id))
    assert ack["operation"] == msg["operation"] and ack["provider"] == msg["provider"]
    assert ack["revision"] == msg["expected_revision"] + 1
    items = safe(frame(ws, "cloud:credential:items", provider=msg["provider"]))
    assert items["revision"] == ack["revision"]
    status = safe(frame(ws, "config"))
    assert offer(status, msg["provider"])["revision"] == ack["revision"]
    return status


def test_reviewed_pool_preserves_sibling_credentials_and_rejects_stale_owner(tmp_path, selected):
    path = tmp_path / "config/llm_config.json"
    with running(tmp_path, mode="native") as host, host.ws() as one, host.ws() as two:
        sid = native_session(one)
        native_session(two)
        chat = options(one, sid)["current"]
        first = offer(config(one))
        assert first["base_url"] == BASE and first["count"] == 0
        assert first == offer(config(two))
        setup = draft(first, key=FIRST)
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
            frame(detached, "hello")
            assert "api_key_review" not in json.dumps(config(detached))
            apply(detached, "denied", setup, reject=True)
        one_key = apply(one, "initial", setup)
        primary, = one_key["credentials_by_provider"]["openai"]
        saved = path.read_bytes()
        apply(two, "old-selection", draft(first, key=SECOND), reject=True)
        apply(one, "initial", setup, reject=True)
        assert path.read_bytes() == saved
        before = json.loads(saved)["cloud"]["credential_pools"]["openai"][0]
        two_keys = apply(two, "backup", draft(offer(one_key), "add", key=SECOND))
        assert two_keys["credentials_by_provider"]["openai"][0] == primary
        current, backup = json.loads(path.read_bytes())["cloud"]["credential_pools"]["openai"]
        assert current == before and backup["id"] != primary["id"]
        both = offer(two_keys)
        saved = path.read_bytes()
        apply(one, "bulk-clear", draft(both, "clear"), reject=True)
        apply(one, "bulk-replace", draft(both, key=FIRST), reject=True)
        apply(one, "missing", draft(both, "remove", credential_id="nonexistent"), reject=True)
        assert path.read_bytes() == saved
        remaining = apply(one, "remove", draft(both, "remove", credential_id=primary["id"]))
        assert json.loads(path.read_bytes())["cloud"]["credential_pools"]["openai"] == [backup]
        single = offer(remaining)
        apply(one, "last-remove", draft(single, "remove", credential_id=backup["id"]), reject=True)
        replaced = apply(one, "replace", draft(single, key=FIRST))
        apply(one, "clear", draft(offer(replaced), "clear"))
        assert options(one, sid)["current"] == chat
        assert offer(config(two))["count"] == 0


def test_review_expires_when_host_is_replaced_even_at_unchanged_revision(tmp_path, selected):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        review = offer(config(ws))
        saved = apply(ws, "initial", draft(review, key=FIRST))
        old = offer(saved)
    selected.pop(PROVISION)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        new = offer(config(ws))
        assert old["guard"] != new["guard"] and old["revision"] == new["revision"]
        apply(ws, "expired", draft(old, "clear"), reject=True)
        apply(ws, "confirmed", draft(new, "clear"))


def test_review_binds_exact_fields_destination_provider_and_confirmation(tmp_path, selected):
    path = tmp_path / "config/llm_config.json"
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        state = config(ws)
        review = offer(state)
        for row in state["providers"]:
            if "api_key_review" in row:
                assert offer(state, row["name"])["base_url"].startswith("https://")
        proposal = draft(review, key=FIRST)
        before = path.read_bytes()
        for n, delta in enumerate([
            {"approved": 1}, {"approved": False}, {"expected_revision": -1},
            {"expected_revision": True}, {"expected_guard": "0" * 64},
            {"expected_guard": offer(state, "anthropic")["guard"]},
            {"operation": "add"}, {"operation": "set "}, {"account_id": "x"},
            {"base_url": BASE + "/"}, {"base_url": "http://127.0.0.1:9999/v1"},
            {"base_url": "https://example.invalid"}, {"provider": "OpenAI"},
            {"provider": "openai-codex"}, {"provider": "azure-foundry"},
            {"provider": "lmstudio"}, {"provider": "custom-abc"},
            {"key": " " + FIRST}, {"key": "a,b"}, {"key": "a\n"}, {"key": "a" * 16385},
            {"key": "広告"}, {"secret": SECOND}, {"label": "overridden"},
            {"type": "cloud:credential:set"},
        ]):
            apply(ws, f"no-{n}", {**proposal, **delta}, reject=True)
        for field in ("approved", "base_url", "expected_revision", "expected_guard", "key"):
            apply(ws, "no-" + field, {k: v for k, v in proposal.items() if k != field}, reject=True)
        assert before == path.read_bytes()
        assert offer(config(ws)) == review


def test_no_review_without_a_current_model_credential_store(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        assert "api_key_review" not in json.dumps(config(ws))
        assert not (tmp_path / "private/secretstore.key").exists()


def test_review_omits_overrides_and_cannot_drop_a_hidden_row(tmp_path, selected):
    path = tmp_path / "config/llm_config.json"
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        command(ws, "set", "old", key=FIRST)
        command(ws, "set", "other", provider="anthropic", key=SECOND)
    selected.pop(PROVISION)
    document = json.loads(path.read_bytes())
    cloud = document["cloud"]
    cloud.setdefault("provider_options", {})["openai"] = {"base_url":"http://127.0.0.1:1/v1"}
    cloud["credential_pools"]["anthropic"].append({"id":"held", "secret":""})
    path.write_text(json.dumps(document))
    saved = path.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        rows = {r["name"]: r for r in config(ws)["providers"]}
        for name in ("openai", "anthropic"):
            assert "api_key_review" not in rows[name]
        assert "api_key_review" in rows["gemini"]
        assert path.read_bytes() == saved


def test_simultaneous_review_commits_once_and_keeps_a_legacy_primary(tmp_path, selected):
    path = tmp_path / "config/llm_config.json"
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        command(ws, "set", "original", key=FIRST)
    selected.pop(PROVISION)
    document = json.loads(path.read_bytes())
    cloud = document["cloud"]
    primary, = cloud["credential_pools"].pop("openai")
    cloud["keys"]["openai"] = primary["secret"]
    path.write_text(json.dumps(document))
    with running(tmp_path, mode="native") as host, host.ws() as a, host.ws() as b:
        native_session(a)
        native_session(b)
        review = offer(config(a))
        assert review == offer(config(b)) and review["count"] == 1
        change = draft(review, "add", key=SECOND)
        for owner, marker in ((a, "left"), (b, "right")):
            owner.send(json.dumps({**change, "request_id":marker}))
        replies = []
        for owner, marker in ((a, "left"), (b, "right")):
            for _ in range(20):
                reply = safe(json.loads(owner.recv(timeout=5)))
                if reply.get("request_id") == marker:
                    replies.append(reply)
                    break
        assert {r["type"] for r in replies} == {"cloud:credential:accepted", "cloud:credential:rejected"}
        assert {r["request_id"] for r in replies} == {"left", "right"}
        fresh = offer(config(a))
        assert fresh["revision"] == review["revision"] + 1 and fresh["count"] == 2
        saved = json.loads(path.read_bytes())["cloud"]
        assert saved["keys"]["openai"] == primary["secret"]
        backup, = saved["credential_pools"]["openai"]
        apply(a, "drop-legacy", draft(fresh, "remove", credential_id="legacy-primary"))
        final = json.loads(path.read_bytes())["cloud"]
        assert "openai" not in final["keys"] and final["credential_pools"]["openai"] == [backup]


def test_guarded_key_selection_only_changes_reviewed_metadata(tmp_path, selected):
    path = tmp_path / "config/llm_config.json"
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        initial = offer(config(ws))
        assert initial["pool_controls"] is True
        first = apply(ws, "a", draft(initial, key=FIRST, local_label="Personal"))
        both = apply(ws, "b", draft(offer(first), "add", key=SECOND, local_label="Backup"))
        rows = both["credentials_by_provider"]["openai"]
        assert [item["local_label"] for item in rows] == ["Personal", "Backup"]
        before = json.loads(path.read_bytes())["cloud"]["credential_pools"]["openai"]
        backup_id = rows[1]["id"]
        disable = draft(offer(both), "enable", credential_id=backup_id, enabled=False)
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as child:
            frame(child, "hello")
            apply(child, "child", disable, reject=True)
        apply(ws, "extra", dict(disable, key=FIRST), reject=True)
        disabled = apply(ws, "disable", disable)
        apply(ws, "stale", disable, reject=True)
        assert disabled["credentials_by_provider"]["openai"][1]["enabled"] is False
        moved = apply(ws, "priority", draft(offer(disabled), "priority", credential_id=backup_id, priority=-4))
        rotated = apply(ws, "rotate", draft(offer(moved), "strategy", strategy="round_robin"))
        assert rotated["credential_strategy_by_provider"]["openai"] == "round_robin"
        after = json.loads(path.read_bytes())["cloud"]["credential_pools"]["openai"]
        assert after == [before[0], dict(before[1], enabled=False, priority=-4)]


def test_custom_key_nickname_is_separate_from_legacy_labels(tmp_path, selected):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        initial = offer(config(ws))
        assert initial["custom_nickname"] is True
        for label in [FIRST, "sk-example", "invalid\nlabel", "A" * 81]:
            apply(ws, "denied", draft(initial, key=FIRST, nickname=label), reject=True)
        updated = apply(ws, "ok", draft(initial, key=FIRST, nickname="Design team 2"))
        row, = updated["credentials_by_provider"]["openai"]
        assert row["reviewed_nickname"] == "Design team 2"
        assert "local_label" not in row
        assert offer(updated)["single_key_strategy"] is True
        changed = apply(ws, "preset", draft(offer(updated), "strategy", strategy="round_robin", single_key=True))
        assert changed["credential_strategy_by_provider"]["openai"] == "round_robin"


def test_go_key_invites_review_in_an_empty_picker_without_selecting_a_model(tmp_path, selected):
    name = "opencode-go"
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        original = options(ws, sid)
        assert "go_listing_needed" not in original
        reviewed = offer(config(ws), name)
        assert reviewed["base_url"] == "https://opencode.ai/inference/go"
        apply(ws, "save-go", draft(reviewed, provider=name, key=FIRST))
        after = options(ws, sid)
        assert after["go_listing_needed"] is True and after["current"] == original["current"]
        assert name not in [row["id"] for row in after["providers"]]
        assert reviewed["guard"] not in json.dumps(after)
        host.shutdown()
    selected.pop(PROVISION, None)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        assert options(ws, sid)["go_listing_needed"] is True
        apply(ws, "clear-go", draft(offer(config(ws), name), "clear", provider=name))
        assert "go_listing_needed" not in options(ws, sid)
        host.shutdown()

"""Review dedicated web and model service credentials without reaching any service."""

import base64
import json
import os
import re
from pathlib import Path

import pytest

from tests.test_rust_host import BINARY, frame, native_session, provider, running
from tests.test_rust_host_credentials import FIRST, SECOND, safe, selected
from tests.test_rust_host_search_choices import item, read, select
from tests.test_rust_host_service_settings import settings
from tests.test_rust_host_web import command, disabled
from tests.test_rust_host_windows import moved, open_window, pinned


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")
HUB = ("models", "huggingface")
EXA = ("web", "exa")
SCHEMA = "variant1.service-keys.v1"


def invoke(ws, action, rid, ok=True, **body):
    ws.send(json.dumps({"type": f"service-keys:{action}", "request_id": rid, **body}))
    reply = safe(frame(ws, "service-keys:result", operation=action, request_id=rid, ok=ok))
    assert reply["schema"] == SCHEMA and reply["session_id"] == body["session_id"]
    if not ok:
        assert set(reply) == {"type", "schema", "operation", "request_id", "session_id", "ok", "error"}
    return reply


def get(ws, sid, rid="read", access=True):
    reply = invoke(ws, "get", rid, session_id=sid)
    assert reply["access"] is access
    assert re.fullmatch("[0-9a-f]{64}", reply["review_id"])
    assert reply["expires_in_ms"] == 120000
    items = {(r["service"], r["provider"]): r for r in reply["items"]}
    assert len(items) == len(reply["items"])
    for row in items.values():
        assert set(row) == {"service", "provider", "destination", "stored", "active"}
        assert isinstance(row["stored"], bool) and isinstance(row["active"], bool)
        assert row["destination"].startswith("https://")
    return reply, items


def apply(ws, review, target, key=FIRST, rid="write", ok=True, **changes):
    approval, items = review
    row = items[target]
    fields = {"session_id": approval["session_id"], "confirmed": True, "review_id": approval["review_id"],
              **{k: row[k] for k in ("service", "provider", "destination")}}
    action = "set" if key is not None else "clear"
    if key is not None:
        fields["key"] = key
    reply = invoke(ws, action, rid, ok=ok, **{**fields, **changes})
    if ok:
        assert all(reply[k] == row[k] for k in ("service", "provider", "destination"))
        assert not {"key", "review_id", "items"}.intersection(reply)


@pytest.mark.parametrize("target", [HUB, EXA])
def test_select_save_replace_reopen_clear_only_the_reviewed_key(tmp_path, provider, selected, disabled, target):
    tools, config = disabled
    before = tools.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        initial = get(ws, sid)
        assert not initial[1][target]["stored"]
        assert initial[1][HUB]["destination"] == "https://huggingface.co"
        assert initial[1][EXA]["destination"] == "https://api.exa.ai"
        apply(ws, initial, target)
        first = config.read_bytes()
        apply(ws, initial, target, SECOND, "duplicate", ok=False)
        assert config.read_bytes() == first
        current = get(ws, sid)
        assert current[1][target]["stored"]
        assert settings(ws)[":".join(target)]["stored"]
        apply(ws, current, target, SECOND, "replace")
        host.shutdown()
    assert all(v.encode() not in config.read_bytes() for v in (FIRST, SECOND))
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        restore = get(ws, native_session(ws))
        assert restore[1][target]["stored"]
        apply(ws, restore, target, None, "clear")
        empty = get(ws, sid)
        assert not empty[1][target]["stored"]
        apply(ws, empty, target, None, "again", ok=False)
        host.shutdown()
    assert tools.read_bytes() == before and not provider.calls and not provider.searches


def test_empty_store_and_overridden_destinations_cannot_be_edited(tmp_path, provider, disabled):
    _, config = disabled
    before = config.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        state, rows = get(ws, sid, access=False)
        assert not rows
        invoke(ws, "set", "locked", ok=False, session_id=sid, confirmed=True, review_id=state["review_id"],
               service="web", provider="exa", destination="https://api.exa.ai", key=FIRST)
        host.shutdown()
    assert not provider.calls and config.read_bytes() == before


def test_untrusted_provider_options_hide_only_the_affected_keys(tmp_path, provider, selected, disabled):
    tools, config = disabled
    doc = json.loads(config.read_bytes())
    doc["cloud"].setdefault("provider_options", {}).update({
        "service-models-huggingface": {"enabled": False},
        "service-web-exa": {"base_url": provider.origin},
    })
    config.write_text(json.dumps(doc))
    tools.write_text(json.dumps({"web_search": {"tavily": {"base_url": provider.origin}}}))
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        review, items = get(ws, native_session(ws))
        assert not {HUB, EXA, ("web", "tavily")}.intersection(items)
        assert ("web", "parallel") in items and provider.origin not in json.dumps(review)
        host.shutdown()


def test_approvals_are_private_consumed_and_bound_to_destination_and_current_view(tmp_path, provider, selected, disabled):
    _, config = disabled
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as other:
        sid = native_session(ws)
        assert native_session(other) == sid
        before = config.read_bytes()
        first = get(ws, sid)
        apply(other, first, HUB, ok=False)
        get(ws, sid, "supersede")
        apply(ws, first, HUB, ok=False)
        for i, fields in enumerate([
            {"destination": provider.origin}, {"confirmed": False}, {"confirmed": 1},
            {"extra": "drop"}, {"provider": "openai"}, {"service": "tts"},
            {"key": " first"}, {"key": "X" * 8193}, {"key": "X\nY"},
        ]):
            current = get(ws, sid)
            invoke(ws, "set", f"refuse-{i}", ok=False,
                   **{"session_id": sid, "review_id": current[0]["review_id"], "confirmed": True,
                      "service": "web", "provider": "exa", "destination": "https://api.exa.ai",
                      "key": FIRST, **fields})
            apply(ws, current, EXA, rid=f"spent-{i}", ok=False)
        old = get(ws, sid)
        with host.ws(pinned(sid, view_handoff=1)) as window:
            ident = open_window(window, sid)
            moved(ws, window, sid, ident)
            invoke(window, "get", "detached", ok=False, session_id=sid)
            moved(window, ws, sid, ident, "return", "dock")
        apply(ws, old, HUB, ok=False)
        assert config.read_bytes() == before and not provider.calls
        host.shutdown()


def test_provider_roundtrip_and_settings_change_revoke_prior_consent(tmp_path, selected, provider, disabled):
    _, config = disabled
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as other:
        sid = native_session(ws)
        assert native_session(other) == sid
        before = config.read_bytes()
        pending = get(ws, sid)
        command(other, "set", "temporary", provider="ddgs")
        command(other, "set", "back", provider="disabled")
        apply(ws, pending, EXA, ok=False)
        assert config.read_bytes() == before
        pending = get(ws, sid)
        apply(other, get(other, sid), HUB)
        stored = config.read_bytes()
        apply(ws, pending, HUB, key=SECOND, ok=False)
        assert config.read_bytes() == stored
        select(ws, read(ws), "exa")
        proposal = get(ws, sid)
        assert proposal[1][EXA]["active"]
        apply(ws, proposal, EXA)
        assert item(read(ws), "exa")["access"] == "anonymous"
        assert not provider.searches and not provider.calls
        host.shutdown()


@pytest.mark.skipif(os.name == "nt", reason="Windows uses the current user's DPAPI store")
@pytest.mark.parametrize("target", [HUB, EXA])
def test_changing_the_store_invalidates_a_service_key_review(tmp_path, selected, provider, disabled, target):
    _, config = disabled
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        first = get(ws, sid)
        original = config.read_bytes()
        path = Path(selected["VARIANT1_RUST_SERVICE_CREDENTIALS"])
        path.write_bytes(base64.urlsafe_b64encode(os.urandom(32)))
        apply(ws, first, target, ok=False)
        assert config.read_bytes() == original
        assert not provider.searches and not provider.calls
        host.shutdown()


def test_mixed_records_are_preserved_and_not_offered(tmp_path, selected, provider, disabled):
    _, config = disabled
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        apply(ws, get(ws, sid), EXA)
        host.shutdown()
    saved = json.loads(config.read_bytes())
    rows = saved["cloud"]["credential_pools"]["service-web-exa"]
    rows.append({**rows[0], "id": "another-key"})
    config.write_text(json.dumps(saved))
    original = config.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        pending, items = get(ws, native_session(ws))
        assert HUB in items and EXA not in items
        invoke(ws, "clear", "unlisted", ok=False, session_id=sid, confirmed=True,
               review_id=pending["review_id"], service="web", provider="exa", destination="https://api.exa.ai")
        assert config.read_bytes() == original
        assert not provider.calls and not provider.searches
        host.shutdown()

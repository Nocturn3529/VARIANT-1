"""Isolated setup of dormant direct messaging accounts. Never start an adapter."""

import json
import re
import sqlite3
import uuid
from contextlib import closing

import pytest

from messaging_gateway.base import MessageEnvelope
from messaging_gateway.credentials import MessagingCredentialStore
from messaging_gateway.gateway import MessagingGateway
from messaging_gateway.store import MessagingIngressStore
from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_credentials import FIRST, SECOND, SERVICE, safe, selected
from tests.test_rust_host_messaging_policy import apply, decision, inventory, save_token


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")
PRIVATE = {"setup_review", "setup_saved", "pairing_guard", "policy_review", "policy_saved"}
TELEGRAM = {"allowed_users": ["42"], "allowed_conversations": ["-23"], "prefix": "☂"}
DISCORD = {"allowed_users": [], "allowed_conversations": ["777"], "prefix": "", "mention_only": True}


def read(ws):
    view = inventory(ws)
    review = view["setup_review"]
    assert review["schema"] == "variant1.messaging-setup.v1" and review["activation"] == "separate"
    assert 1 <= review["remaining_ms"] <= 120_000
    guards = {view["pairing_guard"], *(row["guard"] for row in view["policy_review"]["changes"])}
    for row in review["changes"]:
        assert set(row) == {"adapter", "operation", "configured", "guard"}
        assert row["adapter"] in ("telegram", "discord")
        assert row["operation"] in ("set_token", "clear_token", "access")
        assert isinstance(row["configured"], bool) and re.fullmatch("[a-f0-9]{64}", row["guard"])
        assert row["guard"] not in guards
        guards.add(row["guard"])
        [current] = [c for c in view["adapters"] if c["id"] == row["adapter"]]
        assert row["configured"] is current["credential_configured"]
        assert not current["running"] and not current["connected"] and not current["config"].get("enabled")
    return view


def offer(view, name="telegram", operation="set_token", **payload):
    changes = [row for row in view["setup_review"]["changes"]
               if (row["adapter"], row["operation"]) == (name, operation)]
    if not changes:
        return None
    [change] = changes
    return {"type": "messaging:setup:save", "confirmed": True, "adapter": name, "operation": operation,
            "configured": change["configured"], "expected_setup_guard": change["guard"],
            "client_request_id": str(uuid.uuid4()), **payload}


def submit(ws, msg, *, denied=False):
    ws.send(json.dumps(msg))
    response = safe(frame(ws, "messaging:error" if denied else "messaging:gateway",
                          client_request_id=msg["client_request_id"]))
    assert "setup_review" not in response and msg["expected_setup_guard"] not in json.dumps(response)
    if denied:
        assert not PRIVATE.intersection(response) and response["error"]
    else:
        assert PRIVATE.intersection(response) == {"setup_saved"}
        assert response["setup_saved"] == {"adapter": msg["adapter"], "operation": msg["operation"],
                                           "configured": {"set_token": True, "clear_token": False}.get(
                                               msg["operation"], msg["configured"])}
        assert all(not a["connected"] and not a["running"] for a in response["adapters"])
    return response


def test_new_accounts_and_sender_rules_survive_python_rollback_without_activation(tmp_path, selected, monkeypatch):
    config = tmp_path / "config"
    keys = config / "messaging_credentials.json"
    settings = config / "messaging.json"
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        expected = json.loads(settings.read_bytes())
        for name, rules, token in [("telegram", TELEGRAM, FIRST), ("discord", DISCORD, SECOND)]:
            expected["adapters"][name].update(rules)
            pending = offer(read(ws), name, "access", access=rules)
            submit(ws, pending)
            submit(ws, pending, denied=True)
            before = settings.read_bytes()
            view = read(ws)
            assert not offer(view, name, "clear_token")
            assert not decision(view, name)
            submit(ws, offer(view, name, value=token))
            assert settings.read_bytes() == before
            assert decision(read(ws), name) and not json.loads(before)["enabled"]
        assert not (config / "messaging.sqlite3").exists()
        for secret in (FIRST, SECOND):
            assert secret.encode() not in keys.read_bytes() + settings.read_bytes()

    monkeypatch.setenv("VARIANT1_SECRETSTORE_KEY", selected[SERVICE])
    monkeypatch.delenv("VARIANT1_SECRETSTORE_DISABLED", raising=False)
    old = MessagingCredentialStore(str(keys))
    assert old.token("telegram") == FIRST and old.token("discord") == SECOND
    prior = MessagingGateway(str(settings))
    assert prior.config == expected
    assert not prior.config["enabled"] and not any(a.connected for a in prior.adapters.values())
    for user, room, text, expected in [("42", "-23", "☂ go", True), ("43", "-23", "☂ go", False),
                                       ("42", "23", "☂ go", False), ("42", "-23", "go", False)]:
        assert prior.authorized(MessageEnvelope("telegram", "1", room, user, text))[0] is expected

    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        submit(ws, offer(read(ws), value=SECOND))
        submit(ws, offer(read(ws), "telegram", "clear_token"))
        assert not decision(read(ws), "telegram")
    reopened = MessagingCredentialStore(str(keys))
    assert not reopened.configured("telegram") and reopened.token("discord") == SECOND


@pytest.mark.parametrize("mode", ["native", "native-trial"])
def test_sender_rules_require_no_secret_but_cannot_choose_a_key_store(tmp_path, mode):
    with running(tmp_path, mode=mode) as host, host.ws() as ws:
        native_session(ws)
        current = read(ws)
        assert {row["operation"] for row in current["setup_review"]["changes"]} == {"access"}
        submit(ws, offer(current, "discord", "access", access=DISCORD))
        assert not decision(read(ws), "discord")
        assert not (tmp_path / "config/messaging_credentials.json").exists()


def test_token_bound_to_the_issuing_window_and_exact_review(tmp_path, selected):
    with running(tmp_path, mode="native") as host, host.ws() as owner, host.ws() as other:
        session = native_session(owner)
        settings = tmp_path / "config/messaging.json"
        original = settings.read_bytes()
        native_session(other)
        proposal = offer(read(owner), value=FIRST)
        with host.ws(f"&view_role=detached_chat&view_chat_id={session}") as pinned:
            frame(pinned, "hello")
            submit(pinned, proposal, denied=True)
        before = offer(read(other), value=SECOND)
        submit(other, proposal, denied=True)
        submit(other, before, denied=True)
        prior = offer(read(other), value=SECOND)
        submit(owner, proposal)
        notice = safe(frame(other, "messaging:gateway"))
        assert not PRIVATE.intersection(notice) and "client_request_id" not in notice
        submit(other, prior, denied=True)
        submit(owner, proposal, denied=True)
        stale = offer(read(owner), "telegram", "clear_token")
        save_token(other, SECOND)
        protected = (tmp_path / "config/messaging_credentials.json").read_bytes()
        submit(owner, stale, denied=True)
        assert (tmp_path / "config/messaging_credentials.json").read_bytes() == protected
        assert settings.read_bytes() == original


def test_review_rejects_mismatched_commands_and_hidden_input(tmp_path, selected):
    config = tmp_path / "config"
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        original = (config / "messaging.json").read_bytes()
        for edit in [{"confirmed": False}, {"operation": "clear_token"}, {"adapter": "discord"},
                     {"adapter": "slack"}, {"configured": True}, {"field": "DISCORD_BOT_TOKEN"},
                     {"value": 123}, {"value": None}, {"value": " "}, {"value": FIRST + "\n"},
                     {"value": "a" * 4097}, {"value": "bad\u2069value"}, {"access": TELEGRAM}]:
            action = offer(read(ws), value=FIRST)
            submit(ws, {**action, **edit}, denied=True)
            submit(ws, action, denied=True)
        for changes in [{"allowed_users": [1]}, {"allowed_users": ["1", "1"]}, {"allowed_users": ["-1"]},
                        {"allowed_users": ["9223372036854775808"]}, {"allowed_users": ["001"]},
                        {"allowed_conversations": ["0"]}, {"allowed_conversations": [str(i) for i in range(1, 130)]},
                        {"prefix": "☂" * 43}, {"prefix": "  @"}, {"prefix": "a\u202eb"}, {"allow_all": True},
                        {"mention_only": True}, {"enabled": True}, {"fields": {}}]:
            submit(ws, offer(read(ws), "telegram", "access", access={**TELEGRAM, **changes}), denied=True)
        for changes in [{"mention_only": "yes"}, {"allowed_conversations": ["-9"]},
                        {"allowed_users": ["18446744073709551616"]}]:
            submit(ws, offer(read(ws), "discord", "access", access={**DISCORD, **changes}), denied=True)
        prior = read(ws)
        submit(ws, offer(prior, "discord", "access", access=DISCORD, value=FIRST), denied=True)
        apply(ws, decision(prior), rejected=True)
        stale = offer(read(ws), value=FIRST)
        read(ws)
        submit(ws, stale, denied=True)
        assert (config / "messaging.json").read_bytes() == original
        for filename in ("messaging_credentials.json", "messaging.sqlite3"):
            assert not (config / filename).exists()


def test_enabled_adapter_excludes_setup_even_when_the_gateway_is_off(tmp_path, selected):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        submit(ws, offer(read(ws), value=FIRST))
        apply(ws, decision(read(ws), "telegram"))
        state = read(ws)
        assert not state["enabled"]
        assert all(c["adapter"] == "discord" for c in state["setup_review"]["changes"])
        assert offer(state, "discord", "access")
        apply(ws, decision(state, "telegram"))
        assert offer(read(ws), "telegram", "clear_token")


def test_legacy_credentials_never_shadowed_by_first_save(tmp_path, selected):
    config = tmp_path / "config"
    legacy = config / "connector_auth.json"
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        action = offer(read(ws), value=FIRST)
        data = json.dumps({"discord": {"token": SECOND}}).encode()
        legacy.write_bytes(data)
        submit(ws, action, denied=True)
        state = read(ws)
        assert not offer(state) and not offer(state, "discord")
        assert legacy.read_bytes() == data and not (config / "messaging_credentials.json").exists()


@pytest.mark.parametrize("kind", ["cursor", "state", "pair", "session", "outbox", "incomplete", "commit", "wal"])
def test_prior_account_scope_cannot_move_to_a_new_bot(tmp_path, selected, kind):
    config = tmp_path / "config"
    path = config / "messaging.sqlite3"
    store = MessagingIngressStore(str(path))
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        submit(ws, offer(read(ws), value=FIRST))
        action = offer(read(ws), value=SECOND)
        if kind == "cursor":
            store.set_adapter_cursor("telegram", 1)
        elif kind == "state":
            store.set_adapter_state("telegram", "bot_user_id", "123")
        elif kind == "pair":
            (config / "messaging.json").write_text(json.dumps({
                "pairing": {"approved": [{"platform": "telegram", "user_id": "7"}]}}))
        elif kind == "session":
            (config / "messaging.json").write_text(json.dumps({"sessions": {"telegram:4": "chat"}}))
        elif kind == "outbox":
            with closing(sqlite3.connect(path)) as db:
                db.execute("INSERT INTO messaging_outbox(adapter,conversation_id,message_id,reply,status,"
                           "created_at,updated_at) VALUES('telegram','4','1','local','pending',1,1)")
                db.commit()
        elif kind in {"commit", "wal"}:
            suffix = "-journal" if kind == "commit" else "-wal"
            path.with_name(path.name + suffix).write_bytes(b"unstable journal")
        else:
            path.write_bytes(b"unreadable")
        before = {p.name: p.read_bytes() for p in config.glob("messaging.sqlite3*")}
        protected = (config / "messaging_credentials.json").read_bytes()
        submit(ws, action, denied=True)
        state = read(ws)
        assert not offer(state)
        assert bool(offer(state, "discord")) == (kind not in {"incomplete", "commit", "wal"})
        assert (config / "messaging_credentials.json").read_bytes() == protected
        submit(ws, offer(state, "telegram", "clear_token"))
        assert not offer(read(ws))
        assert {p.name: p.read_bytes() for p in config.glob("messaging.sqlite3*")} == before

"""A manual messaging review can be inspected or declined without a gateway."""

import json
import re
import sqlite3
from contextlib import closing
import uuid

import pytest

from tests.test_rust_host import BINARY, ROOT, frame, running
from tests.test_rust_host_credentials import FIRST, safe, selected
from tests.test_rust_host_messaging_policy import save_token


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native host")
REVIEW = "messaging:live:review"
DECIDE = "messaging:live:decide"


def request(ws, operation=REVIEW, *, adapter="telegram", bot_id="", **extra):
    assert operation == REVIEW or (operation == DECIDE and extra["approved"] is False)
    req = str(uuid.uuid4())
    ws.send(json.dumps({"type": operation, "client_request_id": req, "adapter": adapter,
                        "bot_id": bot_id, **extra}))
    row = safe(frame(ws, "messaging:live:result", client_request_id=req))
    assert row["operation"] == operation.rsplit(":", 1)[1]
    assert row["adapter"] == adapter
    return row


def decline(ws, review):
    return request(ws, DECIDE, approved=False, **{k: review[k] for k in (
        "adapter", "bot_id", "action", "connection_id", "review_id")})


def configure(root):
    path = root / "config/messaging.json"
    path.parent.mkdir(exist_ok=True)
    path.write_text(json.dumps({"enabled": True, "adapters": {
        "telegram": {"enabled": True, "allowed_users": ["7"], "allowed_conversations": ["-21"],
                     "prefix": "never-return-prefix"},
        "discord": {"enabled": True, "allow_all": True, "mention_only": True},
    }}))
    return path


def test_live_review_is_separate_from_enabled_settings_and_decline_is_passive(tmp_path, selected):
    config = configure(tmp_path)
    credentials = config.with_name("messaging_credentials.json")
    before = config.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert frame(ws, "hello")["messaging_live"] is True
        assert request(ws)["status"] == "unavailable"
        save_token(ws, FIRST)
        secret = credentials.read_bytes()
        assert request(ws)["status"] == "bot_id_required"
        assert request(ws, adapter="discord")["status"] == "unavailable"
        assert request(ws, bot_id="00071")["status"] == "unavailable"
        review = request(ws, bot_id="71")
        assert review["status"] == "review" and review["action"] == "start"
        assert review["phase"] == "offline" and review["bot_id"] == "71"
        assert review["credential"] == "saved_bot_token" and review["prior_identity"] is False
        assert review["access"] == {"allow_all": False, "mention_only": False, "prefix_required": True,
                                    "allowed_users": ["7"], "allowed_conversations": ["-21"], "paired_users": []}
        assert "never-return-prefix" not in json.dumps(review)
        assert review["queue"] == {"model_turns": 0, "reconcile": 0, "queued_replies": 0,
                                   "unconfirmed_sends": 0, "held": 0}
        assert 1 <= review["remaining_ms"] <= 120_000
        assert re.fullmatch("[0-9a-f]{64}", review["review_id"])
        assert re.fullmatch("[0-9a-f]{64}", review["connection_id"])
        assert review["review_id"] != review["connection_id"]
        assert decline(ws, review)["status"] == "declined"
        assert decline(ws, review)["status"] == "refused"
        assert not config.with_suffix(".sqlite3").exists()
        assert not config.with_name(".native-messaging.lock").exists()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert frame(ws, "hello")["messaging_live"] is True
        assert decline(ws, review)["status"] == "refused"
        assert request(ws)["status"] == "bot_id_required"
    assert config.read_bytes() == before and credentials.read_bytes() == secret
    assert not config.with_suffix(".sqlite3").exists()


def test_live_review_is_main_only_consumed_and_invalidated_by_other_reads(tmp_path, selected):
    configure(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as other:
        for peer in ws, other:
            assert frame(peer, "hello")["messaging_live"] is True
        ws.send('{"type":"chat:sessions"}')
        sid = frame(ws, "chat:sessions")["active_id"]
        save_token(ws, FIRST)
        review = request(ws, bot_id="93")
        assert review["status"] == "review"
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as child:
            assert frame(child, "hello")["messaging_live"] is False
            assert request(child, bot_id="93")["status"] == "unavailable"
            assert decline(child, review)["status"] == "refused"
        assert decline(other, review)["status"] == "refused"
        assert decline(ws, review)["status"] == "declined"
        stale = request(ws, bot_id="93")
        ws.send('{"type":"messaging:get"}')
        frame(ws, "messaging:gateway")
        assert decline(ws, stale)["status"] == "refused"
        stale = request(ws, bot_id="93")
        newer = request(ws, bot_id="95")
        assert decline(ws, stale)["status"] == "refused"
        assert decline(ws, newer)["status"] == "refused"
        ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
        assert frame(ws, "chat:session")["session"]["id"] == sid
        previous = request(ws, bot_id="93")
        assert previous["status"] == "review"
        ws.send('{"type":"chat:session:new","request_id":"different"}')
        assert frame(ws, "chat:session")["navigation"]["effective_id"] != sid
        assert decline(ws, previous)["status"] == "refused"
    with running(tmp_path, mode="native-trial") as host, host.ws() as ws:
        assert frame(ws, "hello")["messaging_live"] is False
        assert request(ws, bot_id="93")["status"] == "unavailable"
        assert decline(ws, newer)["status"] == "refused"
    assert not (tmp_path / "config/messaging.sqlite3").exists()


@pytest.mark.parametrize("has_owner", (False, True))
def test_review_preserves_an_existing_delivery_and_never_repins(tmp_path, selected, has_owner):
    config = configure(tmp_path)
    data = json.loads(config.read_text())
    data["pairing"] = {"approved": [{"platform": "telegram", "user_id": "33"}]}
    config.write_text(json.dumps(data))
    path = config.with_suffix(".sqlite3")
    private = "synthetic unconfirmed message body"
    with closing(sqlite3.connect(path)) as db, db:
        db.executescript((ROOT / "rust/host/src/gateway/schema.sql").read_text())
        if has_owner:
            db.execute("INSERT INTO messaging_adapter_state VALUES ('telegram', 'bot_user_id', ?, 1)",
                       (json.dumps("44"),))
        db.execute("INSERT INTO messaging_outbox(adapter,conversation_id,message_id,reply,status,"
                   "created_at,updated_at) VALUES ('telegram','-21','82',?,'unknown_effect',1,1)", (private,))
    before = path.read_bytes(), config.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert frame(ws, "hello")["messaging_live"] is True
        save_token(ws, FIRST)
        assert request(ws, bot_id="45")["status"] == "unavailable"
        result = request(ws)
        assert private not in json.dumps(result)
        if has_owner:
            assert result["status"] == "review" and result["prior_identity"] is True
            assert result["bot_id"] == "44" and result["access"]["paired_users"] == ["33"]
            assert result["queue"] == {"model_turns": 0, "reconcile": 0, "queued_replies": 0,
                                       "unconfirmed_sends": 1, "held": 0}
            assert decline(ws, result)["status"] == "declined"
        else:
            assert result["status"] == "unavailable" and not result["review_id"]
    assert (path.read_bytes(), config.read_bytes()) == before
    assert not list(path.parent.glob("messaging.sqlite3-*"))
    assert not path.with_name(".native-messaging.lock").exists()

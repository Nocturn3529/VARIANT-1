"""Python rollback leaves native message deliveries with their original owner."""

import asyncio
from collections import Counter
from contextlib import closing
from pathlib import Path
import sqlite3
from types import SimpleNamespace

import pytest

from messaging_gateway import MessageEnvelope, MessagingGateway
from messaging_gateway.store import MessagingIngressConflict, MessagingIngressStore


SCHEMA = Path(__file__).resolve().parents[2] / "rust/host/src/gateway/schema.sql"


def queue(store, mid, room="21", adapter="telegram"):
    envelope = MessageEnvelope(adapter, str(mid), room, "7", "inert input")
    store.admit(envelope, envelope.text)
    store.mark_routing(envelope)
    store.complete_routed(envelope, reply="synthetic reply")
    return envelope


def native(path, *messages, evidence="ticket"):
    with closing(sqlite3.connect(path)) as db, db:
        db.executescript(SCHEMA.read_text(encoding="utf-8"))
        for msg in messages:
            if evidence in {"ticket", "conflict"}:
                db.execute(
                    "INSERT INTO messaging_native_ticket SELECT ?, request_fingerprint, ?, ? "
                    "FROM messaging_ingress WHERE adapter=? AND conversation_id=? AND message_id=?",
                    (msg.ticket_id, msg.route_key if evidence == "ticket" else "other:room",
                     "session", msg.adapter, msg.conversation_id, msg.message_id),
                )
            else:
                db.execute("INSERT INTO messaging_native_delivery VALUES(?,?,0,15,?,?,?,1)",
                           ("part", msg.ticket_id, "unknown", evidence,
                            "proof" if evidence == "confirmed" else ""))


def receipt(path):
    with closing(sqlite3.connect(path)) as db:
        return tuple(db.execute("SELECT * FROM messaging_outbox ORDER BY adapter,conversation_id,message_id"))


def dispatch(store, msg, sent, *, cancel=False, ready_only=False):
    async def deliver(envelope, text):
        sent.append((envelope.ticket_id, text))
        if cancel:
            raise asyncio.CancelledError()

    fixture = SimpleNamespace(
        ingress=store, _outbound_locks={}, _stats=Counter(),
        adapters={msg.adapter: SimpleNamespace(send_text=deliver)},
    )
    return asyncio.run(MessagingGateway._deliver_outbound(fixture, msg, ready_only=ready_only))


@pytest.mark.parametrize("evidence", ["ticket", "conflict", "awaiting_proof", "confirmed", "not_sent"])
def test_reopen_cannot_send_native_or_ambiguous_pending_reply(tmp_path, evidence):
    path = tmp_path / "messaging.sqlite3"
    store = MessagingIngressStore(str(path))
    msg = queue(store, 1)
    native(path, msg, evidence=evidence)
    before = receipt(path)
    sent = []
    for ready in (True, False):
        reopened = MessagingIngressStore(str(path))
        assert not dispatch(reopened, msg, sent, cancel=True, ready_only=ready)
        assert reopened.pending_outbound(ready_only=ready) == []
        assert reopened.outbound_delivery(msg, ready_only=ready) == ("", 0)
    assert sent == [] and receipt(path) == before


def test_mixed_backlog_advances_to_python_retry_before_page_limit(tmp_path):
    path = tmp_path / "messaging.sqlite3"
    store = MessagingIngressStore(str(path))
    prior = [queue(store, n) for n in range(1, 26)]
    native(path, *prior)
    retry = queue(store, 1, room="22")
    store.confirm_outbound_chunk(retry, 0, 10)
    store.mark_outbound_error(retry, "synthetic failure")
    with closing(sqlite3.connect(path)) as db, db:
        db.execute("UPDATE messaging_outbox SET available_at=0,created_at=1 WHERE conversation_id='21'")
        db.execute("UPDATE messaging_outbox SET available_at=0,created_at=2 WHERE conversation_id='22'")
    before = receipt(path)
    assert store.pending_outbound(adapter="telegram", ready_only=True, limit=1) == [(retry, "synthetic reply")]
    sent = []
    assert dispatch(store, retry, sent, ready_only=True)
    assert sent == [(retry.ticket_id, "reply")]
    assert store.pending_outbound() == []
    assert receipt(path)[:-1] == before[:-1]


def test_lookup_rechecks_ownership_after_selecting_a_python_reply(tmp_path):
    path = tmp_path / "messaging.sqlite3"
    store = MessagingIngressStore(str(path))
    msg = queue(store, 4)
    assert store.pending_outbound() == [(msg, "synthetic reply")]
    assert store.outbound_pending(msg) == "synthetic reply"
    native(path, msg)
    sent = []
    assert not dispatch(store, msg, sent, cancel=True)
    assert not sent and store.outbound_pending(msg) == ""


def test_python_only_delivery_keeps_legacy_schema_and_adapter_scope(tmp_path):
    path = tmp_path / "messaging.sqlite3"
    store = MessagingIngressStore(str(path))
    msg = queue(store, 4, adapter="discord")
    sent = []
    assert store.pending_outbound(adapter="telegram") == []
    assert store.pending_outbound(adapter="discord") == [(msg, "synthetic reply")]
    assert dispatch(store, msg, sent)
    assert not dispatch(store, msg, sent)
    assert sent == [(msg.ticket_id, "synthetic reply")]
    with closing(sqlite3.connect(path)) as db:
        assert db.execute("SELECT name FROM sqlite_master WHERE name GLOB 'messaging_native_*'").fetchall() == []


def test_invalid_ownership_source_cannot_release_a_delivery(tmp_path):
    path = tmp_path / "messaging.sqlite3"
    store = MessagingIngressStore(str(path))
    msg = queue(store, 4)
    with closing(sqlite3.connect(path)) as db, db:
        db.execute("CREATE VIEW messaging_native_ticket AS SELECT 'ignored' AS ticket_id")
    sent = []
    with pytest.raises(MessagingIngressConflict):
        dispatch(store, msg, sent)
    with pytest.raises(MessagingIngressConflict):
        store.pending_outbound()
    assert sent == []

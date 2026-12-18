"""Stopped-profile checks for replies, interrupted routes and work notifications."""

from contextlib import closing
import sqlite3
import time

import pytest

from messaging_gateway.store import MessagingIngressStore
from tests.test_rust_host import BINARY
from tests.test_rust_host_profile_check import check, database, populate
from work_fabric.repository import WorkRepository


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


@pytest.fixture
def gateway(tmp_path):
    path = tmp_path / "config" / "messaging.sqlite3"
    MessagingIngressStore(str(path))
    (path.parent / "llm_config.json").write_text("{}")
    return path


def insert(path, inbound, outbound):
    with closing(sqlite3.connect(path)) as db, db:
        for index, status in enumerate(inbound):
            db.execute("INSERT INTO messaging_ingress(adapter,conversation_id,message_id,"
                       "request_fingerprint,payload_json,status,created_at,updated_at) "
                       "VALUES('private-sentinel','room',?,'private-sentinel','{}',?,1,1)",
                       (str(index), status))
        for index, status in enumerate(outbound):
            db.execute("INSERT INTO messaging_outbox(adapter,conversation_id,message_id,reply,"
                       "status,created_at,updated_at) VALUES('private-sentinel','room',?,"
                       "'private-sentinel',?,1,1)", (str(index), status))


@pytest.mark.parametrize("legacy", [True, False])
def test_unfinished_delivery_is_reported_even_with_gateway_disabled(tmp_path, gateway, legacy):
    insert(gateway, ["routed"] * 3 + ["rejected", "admitted", "routing", "reconciling", "unknown"],
           ["pending", "delivered", "unknown_effect"])
    if legacy:
        populate(gateway, "ALTER TABLE messaging_outbox DROP COLUMN confirmed_chars;"
                          "ALTER TABLE messaging_outbox DROP COLUMN available_at;")
    report = check(tmp_path, upgrade=True)
    assert report["verified_upgrades"] == ["messaging"]
    assert report["stores"]["messaging"] == {
        "queued_inbound": 1, "unconfirmed_inbound": 3, "pending_replies": 1, "unconfirmed_replies": 1
    }
    assert {"pending_messages", "uncertain_effects"} <= set(report["warnings"])
    assert "messaging_enabled" not in report["warnings"]
    assert "pending_reply" not in report["warnings"]
    assert check(tmp_path)["stores"] == report["stores"]
    assert not (gateway.parent / ".native-messaging.lock").exists()


def test_settled_replies_need_no_delivery_warning(tmp_path, gateway):
    insert(gateway, ["routed", "rejected"], ["delivered"])
    report = check(tmp_path, upgrade=True)
    assert not any(report["stores"]["messaging"].values())
    assert not {"pending_messages", "uncertain_effects"}.intersection(report["warnings"])


@pytest.mark.parametrize(("sql", "reason"), [
    ("UPDATE messaging_outbox SET status='unrecognized'", "check_messaging_store"),
    ("UPDATE messaging_ingress SET status='unrecognized'", "check_messaging_store"),
    ("PRAGMA user_version=123", "messaging_upgrade_failed"),
    ("CREATE TRIGGER sentinel BEFORE UPDATE ON messaging_ingress BEGIN SELECT RAISE(IGNORE); END",
     "messaging_upgrade_failed"),
    ("DROP TABLE messaging_outbox; CREATE VIEW messaging_outbox AS SELECT * FROM messaging_ingress",
     "check_messaging_store"),
])
def test_uncertain_schema_cannot_look_ready(tmp_path, gateway, sql, reason):
    insert(gateway, ["routed"], ["pending"])
    populate(gateway, sql)
    assert check(tmp_path, upgrade=True, blocked=True)["reason"] == reason


def test_active_delivery_journal_blocks_inspection(tmp_path, gateway):
    with closing(sqlite3.connect(gateway)) as db:
        db.execute("BEGIN IMMEDIATE")
        db.execute("INSERT INTO messaging_adapter_cursor VALUES('private-sentinel',1,1)")
        db.commit()
        assert check(tmp_path, blocked=True)["reason"] == "pending_sqlite_journal"


def test_unconfirmed_delivery_chunk_survives_a_settled_outbox(tmp_path, gateway):
    insert(gateway, ["routed"], ["delivered"])
    populate(gateway, """
        CREATE TABLE messaging_native_delivery(
            delivery_id TEXT PRIMARY KEY, ticket_id TEXT NOT NULL, start_char INTEGER NOT NULL,
            end_char INTEGER NOT NULL, digest TEXT NOT NULL, status TEXT NOT NULL,
            receipt TEXT NOT NULL DEFAULT '', updated_at REAL NOT NULL);
        INSERT INTO messaging_native_delivery
            VALUES('a','private-sentinel',0,3,'private-sentinel','awaiting_proof','',1);
    """)
    report = check(tmp_path, upgrade=True)
    assert "uncertain_effects" in report["warnings"]
    assert "pending_messages" not in report["warnings"]
    assert report["stores"]["messaging"]["unconfirmed_chunks"] == 1
    populate(gateway, "UPDATE messaging_native_delivery SET status='confirmed'")
    assert "uncertain_effects" not in check(tmp_path, upgrade=True)["warnings"]


def test_unresolved_operations_without_an_active_job_are_visible(tmp_path):
    path = database(tmp_path, "work", "work")
    WorkRepository(str(path))
    with closing(sqlite3.connect(path)) as db, db:
        for state in ("planned", "running", "unknown_effect", "cancelled"):
            db.execute("INSERT INTO work_operation(operation_id,kind,status,scope_json,"
                       "request_fingerprint,created_at,updated_at) VALUES(?, 'fixture', ?,"
                       "'{}','private-sentinel',?,?)", (state, state, time.time(), time.time()))
    report = check(tmp_path, upgrade=True)
    work = report["stores"]["work"]
    assert not work["unfinished"] and not work["unknown_effects"]
    assert work["unfinished_operations"] == 2 and work["unconfirmed_operations"] == 1
    assert {"unfinished_work", "uncertain_effects"} <= set(report["warnings"])


def test_work_outbox_is_independent_of_gateway_and_jobs(tmp_path):
    path = database(tmp_path, "work", "work")
    WorkRepository(str(path))
    with closing(sqlite3.connect(path)) as db, db:
        for index, state in enumerate(["pending", "leased", "dead", "delivered"], start=1):
            db.execute("INSERT INTO work_event(sequence,event_id,aggregate_kind,aggregate_id,"
                       "aggregate_version,event_type,scope_json,actor_kind,actor_id,"
                       "request_fingerprint,created_at) VALUES(?,?,'chat','fixture',?,'test',"
                       "'{}','private-sentinel','private-sentinel','redacted',1)", (index, str(index), index))
            db.execute("INSERT INTO work_outbox(outbox_id,event_id,event_sequence,status,"
                       "available_at,created_at) VALUES(?,?,?,?,1,1)", (str(index), str(index), index, state))
    report = check(tmp_path, upgrade=True)
    work = report["stores"]["work"]
    assert work["unfinished"] == 0
    assert work["pending_notifications"] == 2 and work["failed_notifications"] == 1
    assert {"pending_work_notifications", "failed_work_notifications"} <= set(report["warnings"])
    assert "messaging" not in report["stores"]

"""Offline checks preserve package connector receipts without connecting to a service."""

from contextlib import closing
import sqlite3

import pytest

from tests.test_rust_host import BINARY, native_session, provider, running
from tests.test_rust_host_profile_check import check
from tests.test_rust_host_profile_copy import transfer

pytestmark = pytest.mark.skipif(not BINARY, reason="requires a native Rust host")


@pytest.fixture
def saved(tmp_path):
    root = tmp_path / "profile Ω"
    (root / "config").mkdir(parents=True)
    (root / "config/llm_config.json").write_text('{"cloud":{}}', encoding="utf-8")
    path = root / "data/extensions/mcp-requests.sqlite3"
    path.parent.mkdir(parents=True)
    with closing(sqlite3.connect(path)) as db, db:
        db.executescript("""
            CREATE TABLE sequence(id INTEGER PRIMARY KEY CHECK(id=1), generation INTEGER NOT NULL);
            INSERT INTO sequence VALUES(1,19);
            CREATE TABLE calls(
                key TEXT PRIMARY KEY, fingerprint TEXT NOT NULL,
                state TEXT NOT NULL CHECK(state IN ('unknown_effect','succeeded')), result BLOB);
        """)
        db.executemany("INSERT INTO calls VALUES(?,?,?,?)", [
            ("a" * 64, "b" * 64, "unknown_effect", None),
            ("c" * 64, "d" * 64, "succeeded", b'{"text":"private-sentinel"}'),
        ])
    return root, path


def _records(path):
    with closing(sqlite3.connect(path)) as db:
        return (db.execute("SELECT * FROM sequence").fetchall(),
                db.execute("SELECT * FROM calls ORDER BY key").fetchall())


def test_prior_calls_and_generation_survive_upgrade_and_trial(saved, provider):
    root, path = saved
    (root / "config/llm_config.json").write_bytes((root.parent / "config/llm_config.json").read_bytes())
    prior = _records(path)
    trial = root.parent / "trial"
    expected = {"calls": 2, "unknown_effects": 1, "retired_chats": 0}
    for report in (check(root), transfer(root, trial), check(root, upgrade=True, copy=trial)):
        assert report["stores"]["mcp_requests"] == expected
        assert report["warnings"].count("uncertain_effects") == 1
    assert "mcp_requests" in report["verified_upgrades"]
    with running(trial, mode="native-trial") as host:
        with host.ws() as ws:
            assert native_session(ws)
        host.shutdown()
    assert _records(path) == prior == _records(trial / path.relative_to(root))
    assert check(trial, upgrade=True)["stores"]["mcp_requests"] == expected
    assert not provider.calls


def test_settled_receipts_and_retired_chats_are_counted_without_issuing_a_request(saved):
    root, path = saved
    with closing(sqlite3.connect(path)) as db, db:
        db.executescript("""
            DELETE FROM calls WHERE state='unknown_effect';
            CREATE TABLE retired_chat(chat_id TEXT PRIMARY KEY, retired_at REAL NOT NULL);
            INSERT INTO retired_chat VALUES ('private-sentinel', 123);
        """)
    result = check(root, upgrade=True)
    assert result["stores"]["mcp_requests"] == {"calls": 1, "unknown_effects": 0, "retired_chats": 1}
    assert "uncertain_effects" not in result["warnings"]


@pytest.mark.parametrize("fault", ["bytes", "sequence", "no_counter", "wrong_key", "state", "retired", "orphan"])
def test_unusable_request_ledger_blocks_the_check_and_copy(saved, fault):
    root, path = saved
    if fault == "bytes":
        path.write_bytes(b"private-sentinel")
    elif fault == "orphan":
        path.unlink()
        path.with_name(path.name + "-wal").write_bytes(b"pending")
    else:
        with closing(sqlite3.connect(path)) as db, db:
            db.executescript({
                "sequence": "DROP TABLE sequence; CREATE TABLE sequence(id INTEGER PRIMARY KEY);",
                "no_counter": "DELETE FROM sequence;",
                "wrong_key": "CREATE TABLE old AS SELECT * FROM calls; DROP TABLE calls; ALTER TABLE old RENAME TO calls;",
                "state": "UPDATE calls SET result=NULL WHERE state='succeeded';",
                "retired": "CREATE VIEW retired_chat AS SELECT key AS chat_id,0 AS retired_at FROM calls;",
            }[fault])
    for upgrade in (False, True):
        assert check(root, upgrade=upgrade, blocked=True)["reason"] == "check_mcp_request_store"
    trial = root.parent / "not-created"
    transfer(root, trial, blocked=True)
    assert not trial.exists()


@pytest.mark.parametrize("fault", ["changed", "incomplete", "not_object"])
def test_rehearsal_rejects_altered_or_truncated_receipts_on_a_private_copy(saved, fault):
    root, path = saved
    with closing(sqlite3.connect(path)) as db, db:
        if fault == "changed":
            db.executescript("""
                CREATE TRIGGER changed BEFORE INSERT ON sequence
                BEGIN UPDATE calls SET fingerprint='unexpected'; END;
            """)
        else:
            result = b'{"answer":' if fault == "incomplete" else b"[]"
            db.execute("UPDATE calls SET result=? WHERE state='succeeded'", (result,))
    assert check(root)["stores"]["mcp_requests"]["calls"] == 2
    assert check(root, upgrade=True, blocked=True)["reason"] == "mcp_request_upgrade_failed"


def test_absent_connector_store_remains_absent(tmp_path):
    (tmp_path / "config").mkdir()
    (tmp_path / "config/llm_config.json").write_text('{"cloud":{}}', encoding="utf-8")
    result = check(tmp_path, upgrade=True)
    assert "mcp_requests" not in result["stores"]
    assert "mcp_requests" not in result["verified_upgrades"]
    assert not (tmp_path / "data").exists()

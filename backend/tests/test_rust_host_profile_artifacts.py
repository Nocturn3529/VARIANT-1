"""A stopped profile must retain the grant index used by the native kernel."""

import json
import os
import sqlite3
from contextlib import closing

import pytest

from artifacts.store import ContentAddressedArtifactStore
from tests.test_rust_host import BINARY, native_session, provider, running
from tests.test_rust_host_profile_check import check
from tests.test_rust_host_profile_copy import transfer

pytestmark = pytest.mark.skipif(not BINARY, reason="requires a native Rust host")


@pytest.fixture
def saved(tmp_path):
    profile = tmp_path / "profile Ω"
    root = profile / "data/astb/artifacts"
    root.mkdir(parents=True)
    (profile / "config").mkdir()
    (profile / "config/llm_config.json").write_text('{"cloud":{"keys":{}}}', encoding="utf-8")
    store = ContentAddressedArtifactStore(str(root))
    for scope, kind in [
        ("chat:private-sentinel", "attachment"), ("chat:private-sentinel", "cell_result"),
        ("chat:other", "attachment"),
    ]:
        item = store.put_bytes(b"test payload", scope=scope, kind=kind)
    return profile, root / "artifact-grants.sqlite3", item


def test_upgrade_keeps_scopes_and_distinct_meanings_for_one_blob(saved):
    profile, db, item = saved
    with closing(sqlite3.connect(db)) as conn, conn:
        conn.execute("CREATE TABLE artifact_retired_scope(scope TEXT PRIMARY KEY, retired_at REAL NOT NULL) WITHOUT ROWID")
        conn.execute("INSERT INTO artifact_retired_scope VALUES ('retired-private-sentinel', 123)")
    target = profile.parent / "trial"
    expected = {"objects": 1, "grants": 2, "semantic_grants": 3, "retired_scopes": 1}
    for report in (check(profile), transfer(profile, target), check(profile, upgrade=True, copy=target)):
        assert report["stores"]["artifacts"] == expected
        assert item.sha256 not in json.dumps(report)
    assert "artifacts" in report["verified_upgrades"]


def test_legacy_grants_rehearse_without_upgrading_the_only_copy(saved, provider):
    profile, db, item = saved
    with closing(sqlite3.connect(db)) as conn, conn:
        conn.executescript("DROP TABLE artifact_semantic_grant; DROP TABLE artifact_object;")
    settings = profile / "config/llm_config.json"
    settings.write_bytes((profile.parent / "config/llm_config.json").read_bytes())
    original = check(profile, upgrade=True)
    assert original["stores"]["artifacts"] == {"objects": 0, "grants": 2, "semantic_grants": 0, "retired_scopes": 0}
    assert "artifacts" in original["verified_upgrades"]
    trial = profile.parent / "trial"
    transfer(profile, trial)
    with running(trial, mode="native-trial") as host, host.ws() as ws:
        assert native_session(ws)
        host.shutdown()
    assert not provider.calls
    assert check(profile, upgrade=True) == original
    assert check(trial, upgrade=True)["stores"]["artifacts"] == {
        "objects": 1, "grants": 2, "semantic_grants": 2, "retired_scopes": 0,
    }
    migrated = ContentAddressedArtifactStore(str(trial / "data/astb/artifacts"))
    for scope in ("chat:other", "chat:private-sentinel"):
        assert migrated.stat(item.ref, scope=scope, verify=True).bytes == len(b"test payload")


def test_older_profile_without_a_grant_store_needs_no_artifact_files(tmp_path):
    (tmp_path / "config").mkdir()
    (tmp_path / "config/llm_config.json").write_text('{"cloud":{}}', encoding="utf-8")
    report = check(tmp_path, upgrade=True)
    assert "artifacts" not in report["stores"]
    assert "artifacts" not in report["verified_upgrades"]
    assert not (tmp_path / "data").exists()


@pytest.mark.parametrize("fault", ["bytes", "table", "view", "key", "orphan", "shared", "journal"])
def test_block_invalid_or_unsettled_artifact_indexes_before_transfer(saved, fault):
    profile, db, _ = saved
    if fault == "bytes":
        db.write_bytes(b"private-sentinel")
    elif fault == "orphan":
        db.unlink()
        db.with_name(db.name + "-shm").write_bytes(b"orphan")
    elif fault == "shared":
        os.link(db, profile.parent / "other")
    elif fault == "journal":
        db.with_name(db.name + "-wal").write_bytes(b"pending")
    else:
        with closing(sqlite3.connect(db)) as conn, conn:
            if fault == "table":
                conn.executescript("DROP TABLE artifact_grant; CREATE TABLE artifact_grant(marker TEXT);")
            elif fault == "view":
                conn.executescript("DROP TABLE artifact_object; CREATE VIEW artifact_object AS SELECT * FROM artifact_grant;")
            else:
                conn.executescript("CREATE TABLE old AS SELECT * FROM artifact_grant; DROP TABLE artifact_grant;"
                                   "ALTER TABLE old RENAME TO artifact_grant;")
    expected = "pending_sqlite_journal" if fault == "journal" else "check_artifact_store"
    for upgrade in (False, True):
        assert check(profile, upgrade=upgrade, blocked=True)["reason"] == expected
    target = profile.parent / "not-created"
    transfer(profile, target, blocked=True)
    assert not target.exists()


@pytest.mark.parametrize("fault", ["conflict", "lost_row", "blocked_insert", "extra_grant"])
def test_rehearsal_refuses_inconsistent_or_changed_grants_on_the_private_copy(saved, fault):
    profile, db, _ = saved
    with closing(sqlite3.connect(db)) as conn, conn:
        if fault == "conflict":
            conn.execute("UPDATE artifact_object SET bytes=bytes+1")
        elif fault == "lost_row":
            conn.executescript("""
                CREATE TRIGGER lost AFTER INSERT ON artifact_object
                BEGIN DELETE FROM artifact_grant; END;
                DELETE FROM artifact_object;
            """)
        elif fault == "blocked_insert":
            conn.executescript("""
                DELETE FROM artifact_semantic_grant;
                CREATE TRIGGER blocked BEFORE INSERT ON artifact_semantic_grant
                BEGIN SELECT RAISE(IGNORE); END;
            """)
        else:
            conn.executescript("""
                DELETE FROM artifact_semantic_grant;
                CREATE TRIGGER extra AFTER INSERT ON artifact_semantic_grant
                WHEN NEW.scope != 'extra'
                BEGIN INSERT OR IGNORE INTO artifact_semantic_grant
                  VALUES ('extra',NEW.ref,NEW.sha256,NEW.bytes,NEW.media_type,NEW.kind,NEW.created_at); END;
            """)
    assert check(profile)["stores"]["artifacts"]["grants"] == 2
    assert check(profile, upgrade=True, blocked=True)["reason"] == "artifact_upgrade_failed"

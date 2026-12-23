"""Stopped browser inventory must leave private material and interrupted rows intact."""

from contextlib import closing
import os
import sqlite3

import pytest

from tests.test_rust_host import BINARY
from tests.test_rust_host_profile_check import check
from tests.test_rust_host_profile_copy import transfer
from tests.test_rust_host_profile_handoff import open_profile


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


@pytest.fixture
def stopped(tmp_path, monkeypatch):
    profile = tmp_path.resolve() / "private-sentinel"
    profile.mkdir()
    with open_profile(profile, "native", monkeypatch):
        pass
    return profile, profile / "data/browser/operations"


def test_pending_browser_actions_are_inventoried_without_authentication_or_recovery(stopped):
    profile, folder = stopped
    assert check(profile)["browser_journal"] == {
        "status": "inventory", "operations": 0, "pending": 0, "authenticated": False,
    }
    path = folder / "journal.sqlite3"
    with closing(sqlite3.connect(path)) as db, db:
        db.execute("INSERT INTO operations (id,chat,audience,pending,body,proof) "
                   "VALUES ('pending','chat','window',1,?,?)", (b"private-sentinel", bytes(32)))
    report = check(profile, upgrade=True)
    assert report["browser_journal"] == {
        "status": "inventory", "operations": 1, "pending": 1, "authenticated": False,
    }
    assert "pending_browser_operations" in report["warnings"]
    assert all("browser" not in name for name in report["verified_upgrades"])
    copy = profile.parent / "backup"
    assert "pending_browser_operations" in transfer(profile, copy)["warnings"]
    assert check(profile, copy=copy)["browser_journal"] == report["browser_journal"]
    with closing(sqlite3.connect(path)) as db:
        assert db.execute("SELECT id,pending FROM operations").fetchall() == [("pending", 1)]


@pytest.mark.parametrize("name", ["profile.key", "../operations.identity", "journal.sqlite3"])
def test_missing_browser_component_warns_without_repair(stopped, name):
    profile, folder = stopped
    (folder / name).unlink()
    report = check(profile, upgrade=True)
    assert report["browser_journal"] == {"status": "unavailable"}
    assert "browser_journal_unavailable" in report["warnings"]
    assert not (folder / name).exists()


def test_browser_wal_is_not_checkpointed_or_ignored(stopped):
    profile, folder = stopped
    (folder / "journal.sqlite3-wal").write_bytes(b"private-sentinel")
    assert "browser_journal_unavailable" in check(profile)["warnings"]


@pytest.mark.skipif(os.name != "posix", reason="POSIX permissions and locks")
def test_browser_key_owner_blocks_stopped_check(stopped):
    import fcntl
    profile, folder = stopped
    key = folder / "profile.key"
    with key.open("rb") as handle:
        fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        assert check(profile, blocked=True)["reason"] == "profile_busy_or_unsafe"
    key.chmod(0o644)
    assert "browser_journal_unavailable" in check(profile)["warnings"]

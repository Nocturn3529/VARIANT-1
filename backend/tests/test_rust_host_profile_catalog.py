"""Verify local tool definitions and saved authoring records on a stopped profile."""

from contextlib import closing
import sqlite3

import pytest

from tests.test_rust_host import BINARY, finish, provider, submit, toggle_mutation, worker_reply
from tests.test_rust_host_catalog_controls import catalog, previous_layout
from tests.test_rust_host_profile_check import check
from tests.test_rust_host_profile_copy import transfer
from tests.test_rust_host_profile_handoff import open_profile


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


@pytest.fixture
def saved(tmp_path, monkeypatch, provider):
    root = tmp_path / "prior Ω"
    root.mkdir()
    (tmp_path / "config").rename(root / "config")
    with open_profile(root, "native", monkeypatch):
        pass
    assert not provider.calls
    db = root / "data/astb/kernel-mounts.sqlite3"
    assert db.is_file()
    return root, db


def test_catalog_inventory_and_rehearsal_keep_authoring_records_private(saved):
    profile, db = saved
    with closing(sqlite3.connect(db)) as conn, conn:
        layouts, = conn.execute("SELECT count(*) FROM catalog_layouts").fetchone()
        assert layouts > 0
        conn.execute("INSERT INTO mutation_draft VALUES('draft','private-sentinel',1,1,1,"
                     "'custom','pending','{}','null','null',1,2)")
        conn.execute("INSERT INTO mutation_receipt VALUES('receipt','private-sentinel','draft',"
                     "'saved','{}','private-sentinel',3)")
    copy = profile.parent / "trial"
    for report in (check(profile), transfer(profile, copy),
                   check(profile, upgrade=True, copy=copy)):
        state = report["stores"]["catalog"]
        assert state["layouts"] == layouts
        assert state["drafts"] == state["receipts"] == 1
        assert "preserve_custom_tools" in report["warnings"]
    assert "catalog" in report["verified_upgrades"]


def test_prior_release_and_installed_tool_survive_rehearsal(saved, provider, monkeypatch):
    profile, db = saved
    with open_profile(profile, "native", monkeypatch) as (ws, session):
        sid = session["id"]
        toggle_mutation(ws, sid, True, 0, "done")
        provider.tool = {"category": "build", "code": """
def local_sum(n):
    return n + 7
installed = toolbelt.synthesize(local_sum, slot=7, invoke={"n": 2})
assert installed["installed"] and installed["result"] == 9
"""}
        submit(ws, sid, "write-tool", "prepare a local tool")
        finish(ws, sid, "write-tool")
        assert worker_reply(provider)["status"] == "ok"
        state = catalog(ws)
        assert len(state["active_slots"]) == 1
    prior = previous_layout(profile, sid, state["catalog_release_id"])
    copy = profile.parent / "trial"
    transfer(profile, copy)
    report = check(profile, copy=copy, upgrade=True)
    assert "catalog" in report["verified_upgrades"]
    assert "preserve_custom_tools" in report["warnings"]
    counts = report["stores"]["catalog"]
    assert counts["layouts"] >= 2 and counts["versions"] and counts["receipts"]
    with closing(sqlite3.connect(copy / db.relative_to(profile))) as conn:
        assert conn.execute(
            "SELECT DISTINCT catalog_release_id FROM mounts WHERE chat_id=?", (sid,)
        ).fetchall() == [(prior,)]


def test_damaged_layout_cannot_pass_upgrade_on_either_side(saved):
    profile, db = saved
    copy = profile.parent / "copy"
    transfer(profile, copy)
    with closing(sqlite3.connect(copy / db.relative_to(profile))) as conn, conn:
        assert conn.execute("UPDATE catalog_layouts SET source=?", (b"private-sentinel",)).rowcount
    assert "catalog" in check(profile, upgrade=True)["verified_upgrades"]
    assert check(profile, copy=copy, upgrade=True, blocked=True)["reason"] == "copy_unavailable"
    assert check(copy, upgrade=True, blocked=True)["reason"] == "catalog_upgrade_failed"


def test_mount_schema_blocker_detected_without_touching_original(saved):
    profile, db = saved
    with closing(sqlite3.connect(db)) as conn, conn:
        conn.execute("DROP TABLE mutation_failure")
        conn.execute("CREATE VIEW mutation_failure AS SELECT 1")
    assert check(profile, upgrade=True, blocked=True)["reason"] == "catalog_upgrade_failed"


@pytest.mark.parametrize("suffix", ["-wal", "-journal"])
def test_catalog_pending_writes_block_inspection_and_copy(saved, suffix):
    profile, db = saved
    db.with_name(db.name + suffix).write_bytes(b"private-sentinel")
    assert check(profile, blocked=True)["reason"] == "pending_sqlite_journal"
    copy = profile.parent / "copy"
    assert transfer(profile, copy, blocked=True)["reason"] == "pending_sqlite_journal"
    assert not copy.exists()

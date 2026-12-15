"""Require original settlements, charges and tool receipts in a stopped trial."""

from contextlib import closing
import sqlite3

import pytest

from tests.test_rust_host import BINARY, provider
from tests.test_rust_host_preserved_history import profiles
from tests.test_rust_host_profile_check import check, database


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


def _tools(root):
    return database(root, "astb", "kernel-tool-receipts")


def _admit(root, chat, identifier, *, finished=True):
    with closing(sqlite3.connect(_tools(root))) as db, db:
        db.execute("INSERT INTO kernel_tool_admission VALUES(?,?,?,1,'native','read',?,10)",
                   (identifier, chat, "run", "a" * 64))
        if finished:
            db.execute("INSERT INTO kernel_tool_outcome VALUES(?,'ok','',?,'{}',11)",
                       (identifier, "b" * 64))


@pytest.fixture
def pair(profiles):
    root, trial, chat = profiles
    for path in (root, trial):
        _admit(path, chat, "prior")
    return profiles


def test_new_receipts_in_any_key_order_and_new_charges_can_coexist(pair, provider):
    root, trial, chat = pair
    _admit(trial, chat, "earlier")
    _admit(trial, chat, "subsequent")
    with closing(sqlite3.connect(database(trial))) as db, db:
        for key in ["!first", "~last"]:
            db.execute("INSERT INTO astb_budget_event VALUES(?,?,?,'{}',12)", (key, chat, key))
            db.execute("INSERT INTO astb_budget_charge VALUES(?,?,'{}',?,12)", (chat, key, key))
        db.execute("INSERT INTO astb_run_settlement VALUES(0,?,?,?,'{}','',0,12)", (chat, "new", "new"))
    before = len(provider.calls)
    report = check(root, history=trial, upgrade=True)
    counts = report["verified_receipts"]
    assert counts["run_settlements"] == 2
    assert counts["budget_events"] == counts["budget_charges"] == 2
    assert counts["tool_admissions"] == counts["tool_outcomes"] == 1
    extra = report["trial_additions"]
    assert extra["run_settlements"] == 1
    assert extra["budget_events"] == extra["budget_charges"] == 2
    assert extra["tool_admissions"] == extra["tool_outcomes"] == 2
    assert extra["live_branches"] == extra["turns"] == 0
    assert len(provider.calls) == before


def test_first_tool_store_is_counted_without_implying_any_prior_receipts(pair):
    root, trial, chat = pair
    _tools(root).unlink()
    _admit(trial, chat, "extra", finished=False)
    report = check(root, history=trial)
    assert "tool_admissions" not in report["verified_receipts"]
    assert "tool_outcomes" not in report["verified_receipts"]
    assert report["trial_additions"]["tool_admissions"] == 2
    assert report["trial_additions"]["tool_outcomes"] == 1


@pytest.mark.parametrize(("tools", "change"), [
    (False, "UPDATE astb_run_settlement SET final_reply='private-sentinel'"),
    (False, "UPDATE astb_budget_event SET usage_json='{}'"),
    (False, "DELETE FROM astb_budget_charge"),
    (True, "UPDATE kernel_tool_admission SET request_sha256='private-sentinel'"),
    (True, "UPDATE kernel_tool_outcome SET metadata=x'7b7d'"),
    (True, "DELETE FROM kernel_tool_outcome"),
])
def test_receipt_changes_are_detected_even_if_messages_still_match(pair, tools, change):
    root, trial, _ = pair
    with closing(sqlite3.connect(_tools(trial) if tools else database(trial))) as db, db:
        assert db.execute(change).rowcount > 0
    assert check(root, history=trial, blocked=True)["reason"] == "receipts_unverified"


def test_rehearsal_cannot_fill_in_missing_historical_evidence(pair):
    root, trial, chat = pair
    for path in (root, trial):
        _admit(path, chat, "interrupted", finished=False)
    assert check(root, history=trial, upgrade=True)["verified_receipts"]["tool_outcomes"] == 1
    _tools(trial).unlink()
    assert check(root, history=trial, blocked=True)["reason"] == "receipts_unverified"


def test_broken_uniqueness_cannot_hide_a_conflicting_charge(pair):
    root, trial, _ = pair
    with closing(sqlite3.connect(database(trial))) as db, db:
        db.executescript("""
            ALTER TABLE astb_budget_charge RENAME TO prior;
            CREATE TABLE astb_budget_charge AS SELECT * FROM prior;
            INSERT INTO astb_budget_charge SELECT chat_id,run_id,'{}',event_id,created_at FROM prior;
            DROP TABLE prior;
        """)
    assert check(root, history=trial, blocked=True)["reason"] == "receipts_unverified"

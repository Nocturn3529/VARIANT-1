"""Checking a stopped profile counts only live bindings from another OS."""

from contextlib import closing
import json
import os
import sqlite3

import pytest

from tests.test_rust_host import BINARY, native_session, running
from tests.test_rust_host_continuity import new_chat
from tests.test_rust_host_electron_profile import selected
from tests.test_rust_host_profile_check import check, snapshot
from tests.test_rust_host_project_environment import bind

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
FOREIGN = "/private-sentinel/資料" if os.name == "nt" else r"D:\private-sentinel\資料"
WARNING = "foreign_project_paths"


def seeded(tmp_path):
    profile = tmp_path / "profile"
    folder = tmp_path / "private-sentinel"
    folder.mkdir()
    profile.mkdir()
    with running(profile, mode="native") as host:
        with host.ws() as ws:
            first = native_session(ws)
            assert bind(ws, first, "first", str(folder))["ok"]
            second = new_chat(ws)
            assert first != second
            assert bind(ws, second, "second", str(folder))["ok"]
        host.shutdown()
    folder.rmdir()
    return profile, profile / "data/conversations/conversations.sqlite3", first, second


def replace(db, session, path):
    updated = db.execute(
        """UPDATE conversation_session_state SET state_json=json_set(state_json,'$.project',json(?))
           WHERE runtime_chat_id=?""",
        (json.dumps({"root": path, "name": "private-sentinel"}), session),
    )
    assert updated.rowcount == 1


def counted(report, count):
    inventory = report["stores"]["conversations"]
    if count:
        assert report["status"] == "review"
        assert report["warnings"].count(WARNING) == 1
        assert inventory[WARNING] == count
    else:
        assert WARNING not in inventory
        assert WARNING not in report["warnings"]


def test_foreign_folder_count_survives_upgrade_without_exposing_project_data(tmp_path):
    profile, store, first, second = seeded(tmp_path)
    counted(check(profile, upgrade=True), 0)
    with closing(sqlite3.connect(store)) as db, db:
        replace(db, first, FOREIGN)
        replace(db, second, FOREIGN)
    for upgrade in (False, True):
        report = check(profile, upgrade=upgrade)
        counted(report, 2)
        assert all(identifier not in json.dumps(report) for identifier in (first, second))


def test_retired_or_malformed_paths_do_not_offer_foreign_rebinding(tmp_path):
    profile, store, first, second = seeded(tmp_path)
    with closing(sqlite3.connect(store)) as db, db:
        replace(db, first, FOREIGN)
        replace(db, second, FOREIGN)
        db.execute("UPDATE conversation_branch SET tombstoned_at=1 WHERE runtime_chat_id=?", (first,))
    counted(check(profile), 1)
    for path in (None, 4, "../private-sentinel", "T:private-sentinel"):
        with closing(sqlite3.connect(store)) as db, db:
            replace(db, second, path)
        counted(check(profile), 0)
    for invalid in ({"root": FOREIGN, "name": 2}, {"root": FOREIGN, "extra": True}):
        with closing(sqlite3.connect(store)) as db, db:
            db.execute(
                "UPDATE conversation_session_state SET state_json=json_set(state_json,'$.project',json(?)) "
                "WHERE runtime_chat_id=?",
                (json.dumps(invalid), second),
            )
        counted(check(profile), 0)


def test_warning_requires_a_usable_or_absent_project_revision(tmp_path):
    profile, store, _, chat = seeded(tmp_path)
    with closing(sqlite3.connect(store)) as db, db:
        replace(db, chat, FOREIGN)
        db.execute(
            "UPDATE conversation_session_state SET state_json=json_remove(state_json,'$.project_revision') "
            "WHERE runtime_chat_id=?",
            (chat,),
        )
    counted(check(profile), 1)
    for value in (None, True, False, 1.0, "1", -1, 2**63 - 1, 2**63, 0):
        with closing(sqlite3.connect(store)) as db, db:
            db.execute(
                "UPDATE conversation_session_state SET state_json=json_set(state_json,'$.project_revision',json(?)) "
                "WHERE runtime_chat_id=?",
                (json.dumps(value), chat),
            )
        counted(check(profile), int(type(value) is int and value == 0))


def test_electron_copy_keeps_the_warning_and_the_original_path(tmp_path):
    profile, store, first, _ = seeded(tmp_path)
    with closing(sqlite3.connect(store)) as db, db:
        replace(db, first, FOREIGN)
    (profile / "Preferences").write_text("sensitive")
    before = snapshot(profile)
    target = tmp_path / "trial Ω"
    copied = selected(BINARY, profile, "copy", target)
    assert copied["created"] and WARNING in copied["warnings"]
    assert snapshot(profile) == before
    checked = selected(BINARY, profile, "check", "--verify-upgrade", "--verify-copy", target)
    counted(checked, 1)
    counted(check(target, upgrade=True), 1)
    assert checked["verified_copy"] == copied["verified_copy"]
    assert snapshot(profile) == before and not (target / "Preferences").exists()
    assert "private-sentinel" not in json.dumps([copied, checked])
    assert (target / store.relative_to(profile)).read_bytes() == store.read_bytes()

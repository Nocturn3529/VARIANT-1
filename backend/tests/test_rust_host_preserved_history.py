"""Compare a stopped baseline to its trial after legitimate new writes."""

from contextlib import closing
import os
import shutil
import sqlite3
import subprocess

import pytest

from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit
from tests.test_rust_host_profile_check import check, database
from tests.test_rust_host_profile_history import _seed


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


@pytest.fixture
def profiles(tmp_path, provider):
    root = tmp_path / "baseline"
    trial = tmp_path / "trial Ω"
    shutil.copytree(tmp_path / "config", root / "config")
    first, _ = _seed(root)
    shutil.copytree(root, trial)
    return root, trial, first


def test_history_can_match_without_file_equality(profiles):
    root, trial, _ = profiles
    (trial / "new.txt").write_text("private-sentinel")
    assert check(root, copy=trial, blocked=True)["reason"] == "copy_unverified"
    report = check(root, history=trial)
    assert "verified_copy" not in report
    counts = report["verified_history"]
    assert counts["branches"] == 2 and counts["extended_branches"] == 0
    assert counts["turns"] >= 2 and counts["nodes"] == 4 and counts["edges"] >= 2
    assert "trial_additions" not in check(root)
    assert report["trial_additions"]["live_branches"] == 0
    assert set(report["trial_additions"].values()) == {0}


def test_trial_additions_count_new_chats_even_without_a_changed_head(profiles):
    root, trial, _ = profiles
    with running(trial, mode="native-trial") as host:
        with host.ws() as ws:
            native_session(ws)
            ws.send('{"type":"chat:session:new","request_id":"trial-only"}')
            chat = frame(ws, "chat:session")["navigation"]["effective_id"]
            submit(ws, chat, "third", "private-sentinel")
            finish(ws, chat, "third")
        host.shutdown()
    result = check(root, history=trial)
    assert result["verified_history"]["extended_branches"] == 0
    extra = result["trial_additions"]
    assert extra["live_branches"] == extra["turns"] == extra["run_settlements"] == 1
    assert extra["nodes"] == 2 and extra["edges"] > 0
    assert check(root, history=trial, upgrade=True)["trial_additions"] == extra
    assert check(trial, history=root, blocked=True)["reason"] == "history_unverified"


def test_history_comparison_reports_work_enabled_only_in_the_trial(profiles):
    root, trial, _ = profiles
    (trial / "config" / "automations.json").write_text(
        '{"tasks":[{"id":"private-sentinel","enabled":true,"prompt":"private-sentinel"}]}'
    )
    (trial / "config" / "messaging.json").write_text('{"enabled":true,"token":"private-sentinel"}')
    before = check(root, upgrade=True)
    after = check(trial, upgrade=True)
    assert "enabled_automations" not in before["warnings"]
    assert {"enabled_automations", "messaging_enabled"} <= set(after["warnings"])
    compared = check(root, history=trial, upgrade=True)
    assert compared["verified_history"]["nodes"] == 4
    assert compared["status"] == "review"
    assert compared["warnings"] == [*before["warnings"], "trial_needs_review"]
    assert compared["trial_profile"] == after
    assert compared["trial_profile"]["enabled_automations"] == 1
    assert "enabled_automations" not in compared


@pytest.mark.parametrize("change", ["rewind", "removed", "owner", "receipt", "message", "new-parent"])
def test_history_requires_lineage_and_unchanged_records(profiles, change):
    root, trial, chat = profiles
    with closing(sqlite3.connect(database(trial, "conversations", "conversations"))) as db, db:
        cid, head = db.execute("SELECT conversation_id, head_node_id FROM conversation_branch "
                               "WHERE runtime_chat_id=?", (chat,)).fetchone()
        if change == "rewind":
            db.execute("UPDATE conversation_branch SET head_node_id='' WHERE runtime_chat_id=?", (chat,))
        elif change == "removed":
            db.execute("UPDATE conversation_branch SET tombstoned_at=1 WHERE runtime_chat_id=?", (chat,))
        elif change == "owner":
            db.execute("UPDATE conversation_branch SET base_node_id=? WHERE runtime_chat_id=?", (head, chat))
        elif change == "receipt":
            db.execute("UPDATE conversation_turn SET receipt_json=? WHERE conversation_id=?",
                       ('{"result":"private-sentinel"}', cid))
        elif change == "message":
            trigger, sql = db.execute("SELECT name,sql FROM sqlite_schema WHERE type='trigger' "
                                      "AND tbl_name='conversation_node' AND sql LIKE '%BEFORE UPDATE%'").fetchone()
            db.execute(f'DROP TRIGGER "{trigger}"')
            db.execute("UPDATE conversation_node SET content_json=? WHERE node_id=?", ('"changed"', head))
            db.execute(sql)
        else:
            db.execute("INSERT INTO conversation_node(node_id,conversation_id,role,content_json,"
                       "created_at) VALUES ('new-node',?,'user','1',1)", (cid,))
            db.execute("INSERT INTO conversation_edge(edge_id,conversation_id,from_node_id,to_node_id,"
                       "kind,created_at) VALUES ('new-link',?,'new-node',?,'merge',1)", (cid, head))
    assert "conversations" in check(trial, upgrade=True)["verified_upgrades"]
    assert check(root, history=trial, blocked=True)["reason"] == "history_unverified"


def test_history_requires_distinct_stopped_profiles_and_exclusive_options(profiles):
    root, trial, _ = profiles
    assert check(root, history=root, blocked=True)["reason"] == "history_unavailable"
    for flags in [
        ["--verify-history"],
        ["--verify-history", "relative"],
        ["--verify-history", trial, "--verify-copy", trial],
        ["--verify-copy", trial, "--verify-history", trial],
        ["--verify-history", trial, "--verify-history", trial],
    ]:
        result = subprocess.run([BINARY, "--check-profile", root, *flags], cwd=root.parent,
                                capture_output=True, timeout=12, env={"PATH": os.environ["PATH"]})
        assert result.returncode == 2 and not result.stdout

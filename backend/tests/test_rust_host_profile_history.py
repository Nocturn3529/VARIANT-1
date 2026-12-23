"""A byte-identical database can still have a missing or unreadable history."""

from contextlib import closing
import json
import sqlite3

import pytest

from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit
from tests.test_rust_host_profile_check import check, database


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


def _seed(profile):
    with running(profile, mode="native") as host:
        with host.ws() as ws:
            first = native_session(ws)
            submit(ws, first, "one", "private-sentinel")
            finish(ws, first, "one")
            ws.send('{"type":"chat:session:new","request_id":"new"}')
            second = frame(ws, "chat:session")["navigation"]["effective_id"]
            submit(ws, second, "two", "neighbor")
            finish(ws, second, "two")
        host.shutdown()
    return first, second


def _alter(profile, first, second, damage):
    with closing(sqlite3.connect(database(profile, "conversations", "conversations"))) as db, db:
        lookup = "SELECT conversation_id,head_node_id FROM conversation_branch WHERE runtime_chat_id=?"
        cid, head = db.execute(lookup, (first,)).fetchone()
        _, other = db.execute(lookup, (second,)).fetchone()
        if damage in ("missing", "foreign"):
            db.execute("UPDATE conversation_branch SET head_node_id=? WHERE runtime_chat_id=?",
                       (other if damage == "foreign" else "missing-node", first))
        elif damage in ("parent", "cycle"):
            db.execute("INSERT INTO conversation_edge(edge_id,conversation_id,from_node_id,"
                       "to_node_id,kind,created_at) VALUES ('extra',?,?,?,'merge',1)",
                       (cid, other if damage == "parent" else head, head))
        elif damage == "state":
            db.execute("UPDATE conversation_session_state SET state_json='[]' WHERE runtime_chat_id=?",
                       (first,))
            assert db.execute("SELECT changes()").fetchone()[0] == 1
        elif damage == "payload":
            db.execute("INSERT INTO conversation_node(node_id,conversation_id,role,content_json,"
                       "created_at) VALUES ('bad-content',?,'user','{',1)", (cid,))
            db.execute("UPDATE conversation_branch SET head_node_id='bad-content' WHERE runtime_chat_id=?",
                       (first,))


@pytest.mark.parametrize("damage", ["missing", "foreign", "parent", "cycle", "state", "payload"])
def test_upgrade_actually_reads_live_history(tmp_path, provider, damage):
    first, second = _seed(tmp_path)
    assert "conversations" in check(tmp_path, upgrade=True)["verified_upgrades"]
    _alter(tmp_path, first, second, damage)
    assert check(tmp_path)["stores"]["conversations"]["branches"] == 2
    assert check(tmp_path, upgrade=True, blocked=True)["reason"] == "conversation_upgrade_failed"
    assert len(provider.calls) == 2


@pytest.mark.parametrize("damage", ["missing", "foreign", "parent", "cycle", "state", "payload"])
def test_unreadable_history_does_not_switch_or_close_neighbor(tmp_path, provider, damage):
    first, second = _seed(tmp_path)
    _alter(tmp_path, first, second, damage)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        frame(ws, "hello")
        ws.send(json.dumps({"type": "chat:session:get", "id": second}))
        assert frame(ws, "chat:session")["session"]["id"] == second
        ws.send(json.dumps({"type": "chat:session:switch", "id": first, "request_id": "damaged"}))
        rejected = frame(ws, "chat:switch:result", request_id="damaged")
        assert (rejected["status"], rejected["effective_id"]) == ("rejected", second)
        ws.send(json.dumps({"type": "chat:session:get", "id": first}))
        assert frame(ws, "chat:session:error", session_id=first)["error"] == "session_unavailable"
        ws.send('{"type":"chat:session:get"}')
        chat = frame(ws, "chat:session")["session"]
        assert chat["id"] == second and chat["messages"][0]["text"] == "neighbor"
        ws.send('{"type":"chat:sessions"}')
        assert frame(ws, "chat:sessions")["active_id"] == second
        assert len(provider.calls) == 2


@pytest.mark.parametrize("text", ["/system-status", "/remember xyz", "another question"])
def test_incomplete_ancestry_cannot_receive_new_input(tmp_path, provider, text):
    first, second = _seed(tmp_path)
    _alter(tmp_path, first, second, "parent")
    path = database(tmp_path, "conversations", "conversations")

    def heads():
        with closing(sqlite3.connect(path)) as db:
            return db.execute("SELECT branch_id,head_node_id,version FROM conversation_branch "
                              "ORDER BY branch_id").fetchall()

    before = heads()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        frame(ws, "hello")
        submit(ws, first, "do-not-append", text)
        rejected = frame(ws, "chat:rejected", ticket_id="do-not-append")
        assert rejected["error"] == "history_unavailable"
        assert "private-sentinel" not in json.dumps(rejected)
        assert len(provider.calls) == 2
    assert before == heads()


def test_history_verification_ignores_retired_branch_and_checks_older_messages(tmp_path, provider):
    first, second = _seed(tmp_path)
    _alter(tmp_path, first, second, "payload")
    path = database(tmp_path, "conversations", "conversations")
    with closing(sqlite3.connect(path)) as db, db:
        cid, = db.execute("SELECT conversation_id FROM conversation_branch WHERE runtime_chat_id=?",
                          (first,)).fetchone()
        parent = "bad-content"
        for index in range(1001):
            child = f"history-{index}"
            db.execute("INSERT INTO conversation_node(node_id,conversation_id,role,content_json,"
                       "created_at) VALUES (?,?,'user',?,?)", (child, cid, '"earlier"', index + 2))
            db.execute("INSERT INTO conversation_edge(edge_id,conversation_id,from_node_id,to_node_id,"
                       "kind,created_at) VALUES (?,?,?,?,'continuation',?)",
                       (f"link-{index}", cid, parent, child, index + 2))
            parent = child
        db.execute("UPDATE conversation_branch SET head_node_id=? WHERE runtime_chat_id=?", (parent, first))
    assert check(tmp_path, upgrade=True, blocked=True)["reason"] == "conversation_upgrade_failed"
    with closing(sqlite3.connect(path)) as db, db:
        db.execute("UPDATE conversation_branch SET tombstoned_at=1 WHERE runtime_chat_id=?", (first,))
    assert "conversations" in check(tmp_path, upgrade=True)["verified_upgrades"]

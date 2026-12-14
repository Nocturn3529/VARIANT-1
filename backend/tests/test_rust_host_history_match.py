"""A read-only search result identifies a node in one exact conversation branch."""

from contextlib import closing
import json
import sqlite3

import pytest

from tests.test_rust_host import BINARY, frame, provider, running
from tests.test_rust_host_history_pages import _db, _latest, _page, _seed
from tests.test_rust_host_windows import pinned


pytestmark = pytest.mark.skipif(not BINARY, reason="requires native host")


def indexed(profile):
    marker = "cobaltquokka"
    sid, other = _seed(profile, overrides={10:json.dumps("prefix " * 900 + marker + " 大阪")}, indexed=True)
    with closing(sqlite3.connect(_db(profile))) as db:
        branch, = db.execute("SELECT branch_id FROM conversation_branch WHERE runtime_chat_id=?", (sid,)).fetchone()
    return sid, other, branch, marker


def search(ws, term, key):
    ws.send(json.dumps({"type":"chat:search", "query":term, "request_id":key}))
    result = frame(ws, "chat:search:results", query=term)
    assert result.get("request_id") == key
    return result["items"]


def around(ws, term, key, chat, branch):
    ws.send(json.dumps({"type":"chat:history:around", "query":term, "request_id":key,
                        "session_id":chat, "node_id":"m10", "expected_branch_id":branch}))
    return frame(ws, "chat:history:window", request_id=key, session_id=chat, node_id="m10")


def test_anchored_match_does_not_move_chat_history_or_send_another_message(tmp_path, provider):
    sid, other, branch, term = indexed(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        frame(ws, "hello")
        info, _ = _latest(ws, sid)
        assert info["start"] > 10
        first, = search(ws, term, "search.1")
        assert first["session_id"] == sid and first["branch_id"] == branch and first["node_id"] == "m10"
        assert search(ws, "  ", "clear") == []
        assert search(ws, term, "search.2") == [first]
        result = around(ws, term, "select", sid, branch)
        assert result["branch_id"] == branch and result["has_before"] and result["has_after"]
        assert [r["node_id"] for r in result["messages"]] == ["m8","m9","m10","m11","m12"]
        match = result["messages"][2]
        assert term in match["text"] and match["text_offset"] > 0
        assert len(match["text"]) <= 4096 < match["text_total_chars"]
        _page(ws, sid, info["before"])
        with host.ws(pinned(other)) as child:
            frame(child, "hello")
            child.send(json.dumps({"type":"chat:history:around","session_id":sid,"node_id":"m10",
                                   "request_id":"sibling","expected_branch_id":branch}))
            frame(child, "error", error="detached_chat_owner_mismatch")
    assert not provider.calls


def test_branch_mismatch_returns_no_messages_even_when_the_node_is_reachable(tmp_path, provider):
    sid, other, branch, term = indexed(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        frame(ws, "hello")
        _latest(ws, sid)
        for i, expected in enumerate(["wrong", branch + " ", None, False, ""]):
            result = around(ws, term, str(i), sid, expected)
            assert result.get("error") == "history_node_unavailable" and result["messages"] == []
        assert around(ws, term, "sibling", other, branch)["messages"] == []
        assert around(ws, term, "current", sid, branch)["messages"][2]["node_id"] == "m10"
    assert not provider.calls

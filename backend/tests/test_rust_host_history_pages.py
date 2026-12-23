"""Native display pagination is read-only and bound to a single session view."""

from contextlib import closing
import json
import re
import sqlite3

import pytest

from tests.test_rust_host import BINARY, frame, native_session, provider, running
from tests.test_rust_host_commands import utility
from tests.test_rust_host_profile_check import database
from tests.test_rust_host_windows import moved, pinned


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


def _db(profile):
    return database(profile, "conversations", "conversations")


def _seed(profile, count=1201, overrides=None, *, indexed=False):
    with running(profile, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            ws.send('{"type":"chat:session:new","request_id":"second"}')
            other = frame(ws, "chat:session")["session"]["id"]
        host.shutdown()
    with closing(sqlite3.connect(_db(profile))) as db, db:
        cid, = db.execute("SELECT conversation_id FROM conversation_branch WHERE runtime_chat_id=?",
                          (sid,)).fetchone()
        for i in range(count):
            content = (overrides or {}).get(i, json.dumps(f"Line {i}"))
            role = "assistant" if i % 2 else "user"
            text = json.loads(content) if indexed else ""
            db.execute("INSERT INTO conversation_node(node_id,conversation_id,role,content_json,"
                       "created_at,content_text) VALUES(?,?,?,?,?,?)",
                       (f"m{i}", cid, role, content, i + 1, text))
            if indexed:
                db.execute("INSERT INTO conversation_node_fts(node_id,conversation_id,role,content,preview) "
                           "VALUES(?,?,?,?,?)", (f"m{i}", cid, role, text, text))
            if i:
                db.execute("INSERT INTO conversation_edge(edge_id,conversation_id,from_node_id,"
                           "to_node_id,kind,created_at) VALUES(?,?,?,?,'continuation',?)",
                           (f"e{i}", cid, f"m{i-1}", f"m{i}", i + 1))
        db.execute("UPDATE conversation_branch SET head_node_id=? WHERE runtime_chat_id=?",
                   (f"m{count-1}", sid))
    return sid, other


def _latest(ws, sid):
    ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
    reply = frame(ws, "chat:session")
    assert reply["session"]["id"] == sid
    return reply["history_page"], reply["session"]["messages"]


def _page(ws, sid, token, *, error=None, **extra):
    request = {"type": "chat:history:before", "request_id": "older.1-a:b_2", "session_id": sid,
               "before": token, **extra}
    ws.send(json.dumps(request))
    reply = frame(ws, "chat:history:page")
    for key in ("session_id", "before", "request_id"):
        assert reply[key] == request[key]
    assert reply["ok"] is (error is None)
    if error:
        assert reply["error"] == error
        assert "messages" not in reply and "history_page" not in reply
        return None
    return reply["history_page"], reply["messages"]


def _verify(info, rows, start, end, total):
    assert info == {"schema": "variant1.history-page.v1", "start": start, "end": end,
                    "total": total, "has_before": start > 0, "before": info["before"]}
    if start:
        assert re.fullmatch("[a-f0-9]{48}", info["before"])
    else:
        assert info["before"] is None
    assert [row["node_id"] for row in rows] == [f"m{i}" for i in range(start, end)]
    assert [row["text"] for row in rows] == [f"Line {i}" for i in range(start, end)]


def test_pages_cover_every_node_in_order_without_contact_or_duplicate(tmp_path, provider):
    sid, other = _seed(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        frame(ws, "hello")
        info, rows = _latest(ws, sid)
        _verify(info, rows, 201, 1201, 1201)
        for start, end in [(101, 201), (1, 101), (0, 1)]:
            token = info["before"]
            info, rows = _page(ws, sid, token)
            _verify(info, rows, start, end, 1201)
            _page(ws, sid, token, error="history_stale")
        assert _latest(ws, other)[0] == {"schema": "variant1.history-page.v1",
                                         "start": 0, "end": 0, "total": 0,
                                         "has_before": False, "before": None}
    assert not provider.calls


def test_page_proof_is_one_view_only_and_cannot_switch_or_rewind(tmp_path, provider):
    sid, other = _seed(tmp_path)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as observer:
            frame(ws, "hello")
            frame(observer, "hello")
            token = _latest(ws, sid)[0]["before"]
            own = _latest(observer, sid)[0]["before"]
            assert own != token
            _page(observer, sid, token, error="history_stale")
            _page(ws, other, token, error="history_stale")
            _page(ws, sid, token, error="history_stale", limit=50000)
            _page(ws, sid, token, error="history_stale", request_id="invalid request")
            _verify(*_page(observer, sid, own), 101, 201, 1201)
            new = _latest(ws, sid)[0]["before"]
            _page(ws, sid, token, error="history_stale")
            _latest(ws, other)
            _page(ws, sid, new, error="history_stale")
            current = _latest(ws, sid)[0]["before"]
            utility(ws, sid, "advance", "/remember")
            _page(ws, sid, current, error="history_stale")
            latest = _latest(ws, sid)[0]
            assert latest["total"] == 1203
        host.shutdown()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        frame(ws, "hello")
        refreshed = _latest(ws, sid)[0]
        _page(ws, sid, latest["before"], error="history_stale")
        _verify(*_page(ws, sid, refreshed["before"]), 103, 203, 1203)
    assert not provider.calls


def test_detached_reader_is_confined_to_its_own_view(tmp_path, provider):
    sid, other = _seed(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as main:
        frame(main, "hello")
        token = _latest(main, sid)[0]["before"]
        with host.ws("&view_role=detached_chat&view_chat_id=" + sid) as ws:
            frame(ws, "hello")
            own = _latest(ws, sid)[0]["before"]
            _page(ws, sid, token, error="history_stale")
            _page(ws, other, own, error="history_stale")
            _verify(*_page(ws, sid, own), 101, 201, 1201)
    assert not provider.calls


@pytest.mark.parametrize("disconnect", [True, False])
def test_handoff_and_disconnect_require_fresh_reads(tmp_path, provider, disconnect):
    sid, _ = _seed(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as main:
        frame(main, "hello")
        original = _latest(main, sid)[0]["before"]
        with host.ws(pinned(sid, view_handoff=1)) as ws:
            key = frame(ws, "hello", view_handoff=True)["submission_origin"]
            pending = _latest(ws, sid)[0]["before"]
            moved(main, ws, sid, key)
            _page(main, sid, original, error="history_stale")
            _page(ws, sid, pending, error="history_stale")
            live = _latest(ws, sid)[0]["before"]
            _verify(*_page(ws, sid, live), 101, 201, 1201)
            waiting = _latest(main, sid)[0]["before"]
            _page(main, sid, waiting, error="history_stale")
            if not disconnect:
                moved(ws, main, sid, key, "return", "dock")
        if disconnect:
            frame(main, "chat:window:state", state="docked", reason="disconnected")
        _page(main, sid, waiting, error="history_stale")
        fresh = _latest(main, sid)[0]["before"]
        _verify(*_page(main, sid, fresh), 101, 201, 1201)
    assert not provider.calls


def test_encoded_bound_uses_whole_rows_and_marks_oversize(tmp_path, provider):
    big = json.dumps("a" * (4 * 1024 * 1024))
    medium = "न" * 750000
    sid, _ = _seed(tmp_path, 4, {1: big, 2: json.dumps(medium), 3: json.dumps(medium)})
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        frame(ws, "hello")
        info, rows = _latest(ws, sid)
        assert (info["start"], info["end"], info["total"]) == (3, 4, 4)
        assert len(rows) == 1 and rows[0]["text"] == medium
        info, rows = _page(ws, sid, info["before"])
        assert (info["start"], info["end"], info["before"]) == (0, 3, None)
        assert len(json.dumps(rows, ensure_ascii=False).encode()) <= 4 * 1024 * 1024
        assert rows[0]["text"] == "Line 0" and rows[2]["text"] == medium
        assert rows[1] == {"node_id": "m1", "role": "assistant", "ts": 2,
                           "content_omitted": True, "text": "Message too large for this view."}
    with closing(sqlite3.connect(_db(tmp_path))) as db:
        assert db.execute("SELECT content_json FROM conversation_node WHERE node_id='m1'").fetchone() == (big,)
    assert not provider.calls


def test_unreadable_older_node_returns_no_partial_page(tmp_path, provider):
    sid, _ = _seed(tmp_path, 1003, {1: "{"})
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        frame(ws, "hello")
        token = _latest(ws, sid)[0]["before"]
        _page(ws, sid, token, error="history_unavailable")
        _page(ws, sid, token, error="history_stale")
        assert _latest(ws, sid)[0]["total"] == 1003
    assert not provider.calls

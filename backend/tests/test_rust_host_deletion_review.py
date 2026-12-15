"""Reviewed deletion uses only isolated profiles and the loopback fixture."""

import json
import re
import sqlite3
import uuid
from contextlib import closing

import pytest

from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit
from tests.test_rust_host_browser_history import JOURNAL
from tests.test_rust_host_deletion import clean
from tests.test_rust_host_input import fence, queue, send

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def step(ws, sid, action="review", *, ok=True, **payload):
    request = payload.pop("request_id", str(uuid.uuid4()))
    ws.send(json.dumps({"type": "chat:delete:" + action, "id": sid, "request_id": request, **payload}))
    message = json.loads(ws.recv(timeout=15))
    assert message["type"] == "chat:delete:result" and message["action"] == action
    assert message["id"] == sid and message["request_id"] == request
    assert message["ok"] is ok, message
    if ok:
        assert re.fullmatch("[a-f0-9]{48}", message["review_id"])
        assert sid in message["affected"]
        assert message["title"].strip()
        if action == "review":
            assert message["expires_in_ms"] == 30_000
            assert "next_id" not in message
    else:
        assert message["reason_code"] in {"busy", "stale", "unavailable"}
        assert not {"affected", "title", "review_id", "next_id", "cleanup_pending"}.intersection(message)
    return message


def confirm(ws, review, *, ok=True, **args):
    payload = {"review_id": review["review_id"], "approved": True, **args}
    return step(ws, review["id"], "confirm", ok=ok, **payload)


def deleted(ws, review, *, pending=False):
    reply = confirm(ws, review)
    for field in ("scope", "affected", "title", "review_id"):
        assert reply[field] == review[field]
    next_id = reply["next_id"]
    assert next_id and next_id not in review["affected"] and reply["cleanup_pending"] is pending
    items = json.loads(ws.recv(timeout=5))
    assert items["type"] == "chat:sessions" and items["active_id"] == next_id
    remaining = {row["id"] for row in items["items"]}
    assert next_id in remaining and remaining.isdisjoint(review["affected"])
    session = json.loads(ws.recv(timeout=5))
    assert session["type"] == "chat:session" and session["session"]["id"] == next_id
    return next_id


def selected(ws, sid):
    ws.send(json.dumps({"type": "chat:session:switch", "id": sid, "request_id": "select"}))
    assert frame(ws, "chat:session")["session"]["id"] == sid


def test_review_current_chat_confirm_once_and_reopen_replacement(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        frame(ws, "hello", session_delete_review=True)
        ws.send('{"type":"chat:sessions"}')
        listing = frame(ws, "chat:sessions")
        sid = listing["active_id"]
        selected(ws, sid)
        submit(ws, sid, "a", "preserve until confirmed")
        finish(ws, sid, "a")
        ws.send(json.dumps({"type": "chat:session:rename", "id": sid, "title": "A chat Δ"}))
        frame(ws, "chat:sessions")
        review = step(ws, sid)
        assert review["title"] == "A chat Δ" and review["scope"] == "conversation"
        assert review["affected"] == [sid] and "preserve until confirmed" not in json.dumps(review)
        ws.send('{"type":"chat:sessions"}')
        assert frame(ws, "chat:sessions")["active_id"] == sid
        next_id = deleted(ws, review)
        confirm(ws, review, ok=False)
        host.shutdown()
    clean(tmp_path, sid)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == next_id
        assert len(provider.calls) == 1
        host.shutdown()


def test_review_rejects_stale_declined_modified_or_cross_window_confirmations(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        step(ws, sid, ok=False, approved=True)
        step(ws, sid, ok=False, expected_version=1)
        for change in ({"approved": False}, {"approved": 1}, {"approved": None},
                       {"review_id": "stale"}, {"scope": "conversation"}, {"affected": [sid]}):
            review = step(ws, sid)
            confirm(ws, review, ok=False, **change)
            confirm(ws, review, ok=False)
        review = step(ws, sid)
        confirm(ws, review, ok=False, request_id=review["request_id"])
        previous = step(ws, sid)
        latest = step(ws, sid)
        assert latest["review_id"] != previous["review_id"]
        confirm(ws, previous, ok=False)
        confirm(ws, latest, ok=False)
        for change in ({"type": "chat:session:rename", "title": "New title"},
                       {"type": "chat:session:pin", "value": True}):
            review = step(ws, sid)
            ws.send(json.dumps({"id": sid, **change}))
            frame(ws, "chat:sessions")
            assert confirm(ws, review, ok=False)["reason_code"] == "stale"
        review = step(ws, sid)
        ws.send('{"type":"chat:session:new","request_id":"elsewhere"}')
        other = frame(ws, "chat:session")["session"]["id"]
        step(ws, sid, ok=False)
        selected(ws, sid)
        confirm(ws, review, ok=False)
        review = step(ws, sid)
        with host.ws() as second:
            assert native_session(second) == sid
            confirm(second, review, ok=False)
            selected(second, other)
            assert confirm(ws, review, ok=False)["reason_code"] == "busy"
            assert step(ws, sid, ok=False)["reason_code"] == "busy"
        ws.send('{"type":"chat:sessions"}')
        assert {sid, other} == {item["id"] for item in frame(ws, "chat:sessions")["items"]}
        host.shutdown()


def test_legacy_delete_refuses_any_review_fields_without_touching_chat(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        for name, value in (
            ("approved", False), ("confirmed", True), ("review", True), ("review_id", None),
            ("scope", "branch"), ("affected", []), ("expected_revision", 0),
            ("expected_owners", [sid]), ("expected_opaque", None),
        ):
            request = str(uuid.uuid4())
            ws.send(json.dumps({"type": "chat:session:delete", "id": sid,
                                "request_id": request, name: value}))
            frame(ws, "chat:session:error", operation="chat:session:delete", request_id=request)
        ws.send('{"type":"chat:sessions"}')
        assert frame(ws, "chat:sessions")["active_id"] == sid
        host.shutdown()


def test_trial_and_pinned_chats_cannot_review_or_confirm(tmp_path):
    with running(tmp_path, mode="native-trial") as host, host.ws() as ws:
        frame(ws, "hello", session_delete_review=False)
        ws.send('{"type":"chat:sessions"}')
        sid = frame(ws, "chat:sessions")["active_id"]
        selected(ws, sid)
        step(ws, sid, ok=False)
        step(ws, sid, "confirm", ok=False, approved=True, review_id="0" * 48)
        host.shutdown()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        review = step(ws, sid)
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as dock:
            frame(dock, "hello", session_delete_review=False)
            step(dock, sid, ok=False)
            confirm(dock, review, ok=False)
            assert confirm(ws, review, ok=False)["reason_code"] == "busy"
            step(ws, sid, ok=False)
        host.shutdown()


@pytest.mark.parametrize("whole", [True, False])
def test_review_scope_is_the_exact_stored_set_of_live_branches(tmp_path, whole):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        main = native_session(ws)
        host.shutdown()
    child = "chat:fork"
    with closing(sqlite3.connect(tmp_path / "data/conversations/conversations.sqlite3")) as db:
        db.execute(
            "INSERT INTO conversation_branch(branch_id,conversation_id,name,base_node_id,head_node_id,"
            "parent_branch_id,runtime_chat_id,created_at,updated_at) "
            "SELECT 'fork',conversation_id,'Fork',head_node_id,head_node_id,branch_id,?,created_at+1,updated_at+1 "
            "FROM conversation_branch WHERE runtime_chat_id=?", (child, main),
        )
        db.commit()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        frame(ws, "hello")
        ws.send('{"type":"chat:sessions"}')
        assert {r["id"] for r in frame(ws, "chat:sessions")["items"]} == {main, child}
        target = main if whole else child
        selected(ws, target)
        review = step(ws, target)
        assert review["scope"] == ("conversation" if whole else "branch")
        assert review["affected"] == ([main, child] if whole else [child])
        if whole:
            with host.ws(f"&view_role=detached_chat&view_chat_id={child}") as dock:
                frame(dock, "hello")
                assert confirm(ws, review, ok=False)["reason_code"] == "busy"
                step(ws, main, ok=False)
            host.shutdown()
        else:
            assert deleted(ws, review) == main
            host.shutdown()
    if whole:
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            frame(ws, "hello")
            selected(ws, main)
            review = step(ws, main)
            deleted(ws, review)
            host.shutdown()
    clean(tmp_path, *review["affected"])


def test_active_turn_and_parked_input_prevent_deletion_without_being_cancelled(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        review = step(ws, sid)
        submit(ws, sid, "root", "hold")
        start = frame(ws, "start")
        assert provider.hold.wait(4)
        request = str(uuid.uuid4())
        ws.send(json.dumps({"type": "chat:delete:confirm", "id": sid, "request_id": request,
                            "approved": True, "review_id": review["review_id"]}))
        frame(ws, "chat:delete:result", request_id=request, ok=False)
        queue(ws, sid, start, "queued", "follow_up")
        send(ws, sid, "cancel", "explicit", **fence(start))
        frame(ws, "cancelling", accepted=True)
        frame(ws, "run:settled", status="cancelled")
        provider.release.set()
        send(ws, sid, "chat:queue:get", "before")
        before = frame(ws, "chat:queue_snapshot", request_id="before")
        assert [row["state"] for row in before["items"]] == ["parked"]
        assert step(ws, sid, ok=False)["reason_code"] == "busy"
        send(ws, sid, "chat:queue:get", "after")
        after = frame(ws, "chat:queue_snapshot", request_id="after")
        assert after["items"] == before["items"] and after["revision"] == before["revision"]
        assert len(provider.calls) == 1
        host.shutdown()


def test_cleanup_pending_is_a_completed_delete_with_an_independent_retry(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        host.shutdown()
    key = (tmp_path / JOURNAL).with_name("profile.key")
    held = key.with_name("withheld")
    key.rename(held)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        review = step(ws, sid)
        next_id = deleted(ws, review, pending=True)
        confirm(ws, review, ok=False)
        assert not key.exists()
        host.shutdown()
    held.rename(key)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == next_id
        host.shutdown()
    clean(tmp_path, sid)

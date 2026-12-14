"""Interrupted Python chat input must survive an explicitly reviewed host transition."""

from contextlib import closing
import json
import sqlite3

import psutil
import pytest

from tests.test_rust_host import (
    BINARY, adapter_child, finish, frame, native_session, provider, running, submit,
)
from tests.test_rust_host_input import fence, send
from tests.test_rust_host_profile_handoff import open_profile, review

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
DB = "data/astb/astb.sqlite3"


def pending(profile, provider):
    with running(profile, mode="adapter") as host, host.ws() as ws:
        frame(ws, "hello")
        ws.send('{"type":"chat:sessions"}')
        chat = frame(ws, "chat:sessions")["active_id"]
        ws.send(json.dumps({"type": "chat:session:get", "id": chat}))
        frame(ws, "chat:session")
        submit(ws, chat, "held", "hold")
        start = frame(ws, "start", ticket_id="held")
        assert provider.hold.wait(5)
        for delivery, ticket in [("follow_up", "subsequent"), ("steer", "adjustment")]:
            send(ws, chat, "chat", ticket, ticket_id=ticket, delivery=delivery, text=ticket, **fence(start))
            state = frame(ws, "chat:queued", id=ticket)
        adapter, = [child for child in psutil.Process(host.proc.pid).children() if adapter_child(child)]
        adapter.kill()
        assert host.proc.wait(timeout=12) != 0
        provider.release.set()
        return chat, state["queue"]["revision"]


def queue(ws, chat):
    send(ws, chat, "chat:queue:get", "pending")
    return frame(ws, "chat:queue_snapshot", session_id=chat, request_id="pending")


@pytest.mark.parametrize("reopen_python", [False, True])
def test_never_claimed_python_inputs_park_until_review_and_continue(tmp_path, provider, monkeypatch, reopen_python):
    chat, revision = pending(tmp_path, provider)
    if reopen_python:
        with open_profile(tmp_path, "adapter", monkeypatch) as (ws, session):
            assert session["id"] == chat
            waiting = queue(ws, chat)
            assert [i["state"] for i in waiting["items"]] == ["resume_queued", "resume_queued"]
            revision = waiting["revision"]
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == chat
        observed = queue(ws, chat)
        submit(ws, chat, "held", "hold")
        previous = frame(ws, "chat:execution", ticket_id="held")
        assert previous["submission"]["status"] == "unknown"
        assert len(provider.calls) == 1
        assert [(i["ticket_id"], i["state"]) for i in observed["items"]] == [
            ("subsequent", "parked"), ("adjustment", "parked")
        ], observed
        assert observed["revision"] > revision
        send(ws, chat, "chat:queue:continue", "old", ticket_id="subsequent", expected_revision=revision)
        frame(ws, "chat:queue_result", request_id="old", accepted=False, error="stale_queue_revision")
        send(ws, chat, "chat:queue:continue", "review-needed", ticket_id="subsequent",
             expected_revision=observed["revision"])
        held = frame(ws, "chat:queue_result", request_id="review-needed", accepted=False)
        assert held["error"] == "catalog_update_required"
        assert held["queue"]["revision"] == observed["revision"]
        review(ws, chat, 1)
        assert len(provider.calls) == 1
        send(ws, chat, "chat:queue:continue", "continue", ticket_id="subsequent",
             expected_revision=observed["revision"])
        frame(ws, "chat:queue_result", request_id="continue", accepted=True)
        finish(ws, chat, "subsequent")
        assert [i["ticket_id"] for i in queue(ws, chat)["items"]] == ["adjustment"]
        send(ws, chat, "chat:queue:continue", "duplicate", ticket_id="subsequent",
             expected_revision=observed["revision"])
        frame(ws, "chat:queue_result", request_id="duplicate", accepted=False, error="stale_queue_revision")
        assert len(provider.calls) == 2
        assert provider.calls[-1]["messages"][-1]["content"].startswith("subsequent")
        host.shutdown()
    with open_profile(tmp_path, "adapter", monkeypatch) as (ws, session):
        assert session["id"] == chat
        assert [m["text"] for m in session["messages"]].count("subsequent") == 1
        assert [i["ticket_id"] for i in queue(ws, chat)["items"]] == ["adjustment"]
        assert len(provider.calls) == 2


def test_a_claimed_python_ticket_cannot_be_replayed_from_the_queue(tmp_path, provider):
    from session_runtime import SessionRuntimeRepository

    chat, _ = pending(tmp_path, provider)
    store = SessionRuntimeRepository(str(tmp_path / DB))
    claimed = store.claim_ticket(chat, "steer", run_id="previously-selected")
    assert claimed.ticket_id == "adjustment"
    store.transition_ticket("adjustment", "preparing", expected=("selected",))
    store.park_tickets(chat, reason="stopped")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == chat
        review(ws, chat, 1)
        snapshot = queue(ws, chat)
        send(ws, chat, "chat:queue:continue", "uncertain", ticket_id="adjustment",
             expected_revision=snapshot["revision"])
        frame(ws, "chat:queue_result", request_id="uncertain", accepted=False, error="ticket_not_available")
        assert queue(ws, chat) == snapshot
        assert len(provider.calls) == 1
        host.shutdown()
    assert store.get_ticket("adjustment").run_id == "previously-selected"


def test_restart_preserves_reserved_and_uncertain_input_without_queuing_work(tmp_path, provider):
    chat, _ = pending(tmp_path, provider)
    rows = [
        ("selected", "steer", "", "", "queued", "{}", 2.0, "", None),
        ("prior", "follow_up", "", "", "resume_queued", "{}", None, "run", None),
        ("remote", "follow_up", "peer:old", "", "queued", "{}", None, "", None),
        ("foreign", "follow_up", "", "peer-message:old", "queued", "{}", None, "", None),
        ("goal", "steer", "goal:submit", "", "queued", "{}", None, "", None),
        ("answered", "steer", "", "", "resume_queued", "{}", None, "", 3.0),
        ("opaque", "steer", "", "", "queued", '{"opaque":true}', None, "", None),
        ("clarification", "clarification", "", "", "queued", "{}", None, "", None),
    ]
    with closing(sqlite3.connect(tmp_path / DB)) as db, db:
        db.executemany("""INSERT INTO astb_input_ticket
            (ticket_id,delivery,source,client_id,state,proof_json,selected_at,run_id,
             transcript_committed_at,chat_id,text,created_at,updated_at)
            VALUES(?,?,?,?,?,?,?,?,?,?,'leave intact',1,1)""", [(*row, chat) for row in rows])
        db.execute("UPDATE astb_input_ticket SET state='resume_queued' WHERE ticket_id='subsequent'")
    held = None
    for _ in range(2):
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            assert native_session(ws) == chat
            snapshot = queue(ws, chat)
            indexed = {i["ticket_id"]: i["state"] for i in snapshot["items"]}
            for row in rows:
                assert indexed[row[0]] == row[4]
            assert indexed["subsequent"] == indexed["adjustment"] == "parked"
            if held is not None:
                assert snapshot == held
            held = snapshot
            assert len(provider.calls) == 1
            host.shutdown()

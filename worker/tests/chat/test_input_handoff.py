"""Interrupted native input must retain its original ticket and authority."""

from contextlib import closing
import json
import sqlite3

import pytest

from tests.host.test_host import (
    BINARY, finish, frame, native_session, provider, running, submit,
)
from tests.chat.test_input import fence, send

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
DB = "data/astb/astb.sqlite3"


def pending(profile, provider):
    with running(profile, mode="native") as host, host.ws() as ws:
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
        host.proc.kill()
        assert host.proc.wait(timeout=12) != 0
        provider.release.set()
        return chat, state["queue"]["revision"]


def queue(ws, chat):
    send(ws, chat, "chat:queue:get", "pending")
    return frame(ws, "chat:queue_snapshot", session_id=chat, request_id="pending")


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

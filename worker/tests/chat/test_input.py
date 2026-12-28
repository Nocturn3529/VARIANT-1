"""Admission and safe delivery through real WebSocket connections to the native host."""

import json
import sqlite3
import uuid
import zlib
from contextlib import closing
from threading import Event

import pytest

from tests.host.test_host import BINARY, finish, frame, native_session, provider, running, submit


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def send(ws, sid, event, request, **args):
    ws.send(json.dumps({"type": event, "session_id": sid, "request_id": request, **args}))


def fence(start):
    return {name: start[name] for name in ("run_id", "admission_id")}


def queue(ws, sid, start, ticket, delivery):
    send(ws, sid, "chat", ticket, ticket_id=ticket, text=ticket, delivery=delivery, **fence(start))
    return frame(ws, "chat:queued", ticket_id=ticket, delivery=delivery, **fence(start))["queue"]


def test_pause_then_steer_and_follow_up_persist_once_in_the_same_run(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "root", "hold")
        start = frame(ws, "start", ticket_id="root")
        assert provider.hold.wait(3)
        send(ws, sid, "chat:pause", "wrong", run_id="stale")
        frame(ws, "chat:pause_state", accepted=False, error="stale_run", state="running")
        send(ws, sid, "chat:pause", "p", **fence(start))
        pausing = frame(ws, "chat:pause_state", accepted=True, state="pausing")
        queue(ws, sid, start, "later", "follow_up")
        snapshot = queue(ws, sid, start, "now", "steer")
        assert [row["text"] for row in snapshot["items"]] == ["later", "now"]
        send(ws, sid, "chat:queue:remove", "stale", ticket_id="later", expected_revision=0)
        frame(ws, "chat:queue_result", accepted=False, error="stale_queue_revision")
        provider.release.set()
        paused = frame(ws, "chat:pause_state", state="paused", **fence(start))
        assert paused["pause_revision"] > pausing["pause_revision"]
        send(ws, sid, "chat:execution:get", "lookup", ticket_id="now", **fence(start))
        observed = frame(ws, "chat:execution", request_id="lookup", busy=True)
        assert observed["submission"]["status"] == "queued"
        assert len(provider.calls) == 1
        snapshot = {k: v for k, v in paused.items() if k != "accepted"}
        assert observed["pause"] == snapshot
        send(ws, sid, "chat:runtime:get", "state")
        runtime = frame(ws, "chat:runtime", request_id="state")["runtime"]
        assert runtime["pause_state"] == "paused" and runtime["pause_revision"] == paused["pause_revision"]
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as observer:
            frame(observer, "hello")
            send(observer, sid, "chat:execution:get", "lookup", **fence(start))
            assert frame(observer, "chat:execution", request_id="lookup")["pause"] == snapshot
            send(ws, sid, "chat:resume", "r", **fence(start))
            frame(ws, "chat:pause_state", state="running", accepted=True)
            frame(observer, "chat:pause_state", state="running", accepted=True)
            frame(observer, "chat:queue_progress", id="now", state="delivered", **fence(start))
        for ticket in ("now", "later"):
            frame(ws, "chat:queue_progress", id=ticket, state="delivered", **fence(start))
        frame(ws, "done", status="ok", durable=True, **fence(start))
        frame(ws, "run:settled", **fence(start))
        assert len(provider.calls) == 3
        assert [c["messages"][-1]["content"].splitlines()[0] for c in provider.calls] == ["hold", "now", "later"]
        send(ws, sid, "chat:session:get", "current", id=sid)
        messages = frame(ws, "chat:session")["session"]["messages"]
        assert [m["text"] for m in messages] == ["hold", "Answer from test-A", "now", "Answer from test-A", "later", "Answer from test-A"]
        host.shutdown()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        for ticket in ("root", "now", "later"):
            send(ws, sid, "chat:execution:get", ticket, ticket_id=ticket, **fence(start))
            event = frame(ws, "chat:execution", request_id=ticket, busy=False)
            assert event["submission"]["status"] == "settled"
            assert event["submission"]["settlement"] == event["settlement"]
            assert not event["queue"]["items"]
        submit(ws, sid, "root", "hold")
        assert frame(ws, "chat:execution", ticket_id="root")["submission"]["status"] == "settled"
        submit(ws, sid, "root", "different")
        frame(ws, "chat:rejected", error="submission_ticket_conflict")
        assert len(provider.calls) == 3
        submit(ws, sid, "next", "new turn")
        finish(ws, sid, "next")
        assert [c["content"] for c in provider.calls[-1]["messages"] if c["role"] == "user"][:-1] == ["hold", "now", "later"]
        host.shutdown()


def test_cancel_parks_input_until_revision_checked_continue(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "root", "hold")
        start = frame(ws, "start")
        assert provider.hold.wait(3)
        queue(ws, sid, start, "next", "follow_up")
        send(ws, sid, "cancel", "stop", **fence(start))
        frame(ws, "cancelling", accepted=True)
        frame(ws, "run:settled", status="cancelled")
        provider.release.set()
        send(ws, sid, "chat:queue:get", "q")
        parked = frame(ws, "chat:queue_snapshot", request_id="q")
        assert [i["state"] for i in parked["items"]] == ["parked"]
        send(ws, sid, "chat:queue:continue", "stale", expected_revision=0, ticket_id="next")
        frame(ws, "chat:queue_result", accepted=False, error="stale_queue_revision")
        assert len(provider.calls) == 1
        send(ws, sid, "chat:queue:continue", "resume", expected_revision=parked["revision"], ticket_id="next")
        frame(ws, "chat:queue_result", accepted=True)
        finish(ws, sid, "next")
        assert len(provider.calls) == 2
        assert provider.calls[-1]["messages"][-1]["content"].startswith("next")
        host.shutdown()


def test_reconnect_observation_and_tool_proof_never_repeat_a_cell(tmp_path, provider):
    provider.tool = {"category": "build", "code": "open('tested','a').write('x')"}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            origin = frame(ws, "hello")["submission_origin"]
            ws.send('{"type":"chat:sessions"}')
            sid = frame(ws, "chat:sessions")["active_id"]
            ticket = origin + "." + str(uuid.uuid4())
            send(ws, sid, "chat:execution:get", "absent", ticket_id=ticket)
            assert frame(ws, "chat:execution")["submission"]["status"] == "absent"
            submit(ws, sid, ticket, "execute")
            start = frame(ws, "start")
            execution = frame(ws, "activity", event="tool:start", outer_tool_call_id="test-call")["call_id"]
            assert execution and execution != "test-call"
            frame(ws, "run:settled", status="ok")
        with host.ws() as ws:
            frame(ws, "hello")
            send(ws, sid, "chat:execution:get", "proof", ticket_id=ticket, call_ids=["test-call", execution], **fence(start))
            proof = frame(ws, "chat:execution", request_id="proof")
            assert proof["submission"]["status"] == "settled"
            assert {row["call_id"]: row["state"] for row in proof["calls"]} == {
                "test-call": "succeeded", execution: "succeeded",
            }
            assert "tested" not in json.dumps(proof["calls"])
            submit(ws, sid, ticket, "execute")
            assert frame(ws, "chat:execution", ticket_id=ticket)["submission"]["status"] == "settled"
            assert (tmp_path / "tested").read_text() == "x" and len(provider.calls) == 2
            host.shutdown()


def saved_snapshot(root, run):
    with closing(sqlite3.connect(root / "data/agent/snapshots.sqlite3")) as db:
        row = db.execute(
            "SELECT state_blob FROM agent_snapshots WHERE run_id=? ORDER BY seq DESC LIMIT 1",
            (run,),
        ).fetchone()
        assert row is not None
        return json.loads(zlib.decompress(row[0]))


@pytest.mark.parametrize("stopped", [False, True])
def test_checkpoint_follows_committed_tickets_past_a_tool(tmp_path, provider, stopped):
    reached, release = Event(), Event()

    def answer(user):
        if user == "hold":
            return {"category": "build", "code": "open('once','a').write('x')"}
        if stopped and user == "now":
            reached.set()
            release.wait(12)

    provider.tool = answer
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "root", "hold")
        start = frame(ws, "start", ticket_id="root")
        assert provider.hold.wait(4)
        queue(ws, sid, start, "later", "follow_up")
        queue(ws, sid, start, "now", "steer")
        provider.release.set()
        execution = frame(ws, "activity", event="tool:start")["call_id"]
        if stopped:
            try:
                assert reached.wait(10)
                send(ws, sid, "cancel", "stop", **fence(start))
                frame(ws, "cancelling", accepted=True)
            finally:
                release.set()
        done = frame(ws, "done", status="cancelled" if stopped else "ok", durable=True)
        assert "persistence_warning" not in done, done
        frame(ws, "run:settled", **fence(start))
        host.shutdown()

    snapshot = saved_snapshot(tmp_path, start["run_id"])
    rows = snapshot["messages"]
    roles = ["user", "assistant", "tool", "user"]
    if not stopped:
        roles.extend(["assistant", "user"])
    assert [r["role"] for r in rows] == [*roles, "assistant"]
    assert json.loads(rows[2]["content"])["execution_id"] == execution
    assert rows[2]["tool_call_id"] == rows[1]["tool_calls"][0]["id"]
    delivered = [{"ticket_id": "now", "message_index": 3}]
    if not stopped:
        delivered.append({"ticket_id": "later", "message_index": 5})
    assert snapshot["input"]["delivered"] == delivered
    assert snapshot["status"] == ("cancelled" if stopped else "completed")
    assert ("evidence_acceptance" in snapshot) == stopped
    expected = [r["content"] for r in rows if r["role"] != "tool" and not r.get("tool_calls")]
    requests = len(provider.calls)
    for _ in range(2):
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            assert native_session(ws) == sid
            send(ws, sid, "chat:session:get", "read", id=sid)
            session = frame(ws, "chat:session")["session"]
            assert [m["text"] for m in session["messages"]] == expected
            for ticket in ["root", *[d["ticket_id"] for d in delivered]]:
                send(ws, sid, "chat:execution:get", ticket, ticket_id=ticket, **fence(start))
                event = frame(ws, "chat:execution", request_id=ticket)
                assert event["submission"]["status"] == "settled"
            assert len(provider.calls) == requests and (tmp_path / "once").read_text() == "x"
            host.shutdown()
        assert saved_snapshot(tmp_path, start["run_id"]) == snapshot


@pytest.mark.parametrize("initial", [True, False])
def test_interrupted_ticket_only_recovers_saved_input(tmp_path, provider, initial):
    ticket = "root" if initial else "now"
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        with closing(sqlite3.connect(tmp_path / "data/astb/astb.sqlite3")) as db, db:
            db.execute(f"""CREATE TRIGGER lost_ticket BEFORE UPDATE OF transcript_committed_at
                ON astb_input_ticket WHEN NEW.ticket_id='{ticket}'
                BEGIN SELECT RAISE(ABORT,'fixture'); END""")
        submit(ws, sid, "root", "hold")
        if initial:
            frame(ws, "chat:rejected", error="ticket_receipt_unconfirmed")
        else:
            start = frame(ws, "start")
            assert provider.hold.wait(4)
            queue(ws, sid, start, "now", "steer")
            provider.release.set()
            done = frame(ws, "done", durable=False)
            assert "ticket" in done["persistence_warning"]
        host.shutdown()
    with closing(sqlite3.connect(tmp_path / "data/astb/astb.sqlite3")) as db, db:
        db.execute("DROP TRIGGER lost_ticket")
    for _ in range(2):
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            assert native_session(ws) == sid
            send(ws, sid, "chat:execution:get", "proof", ticket_id=ticket)
            item = frame(ws, "chat:execution", request_id="proof")["submission"]
            assert item["status"] == "unknown" and item["transcript_saved"]
            send(ws, sid, "chat:session:get", "check", id=sid)
            rows = frame(ws, "chat:session")["session"]["messages"]
            assert [r["ticket_id"] for r in rows if r["role"] == "user"] == (
                ["root"] if initial else ["root", "now"]
            )
            assert len(provider.calls) == (0 if initial else 1)
            host.shutdown()


@pytest.mark.parametrize("loss", ["checkpoint", "cell", "tool"])
def test_partial_recording_never_replays_a_cell(tmp_path, provider, monkeypatch, loss):
    from tests.host import test_host

    provider.tool = {"category": "build", "code": "open('effect','a').write('x')"}
    cells = tmp_path / "data/astb/kernel-cells.sqlite3"
    ledger = tmp_path / "data/astb/astb.sqlite3"
    if loss == "checkpoint":
        original = test_host.environment
        monkeypatch.setattr(test_host, "environment", lambda profile, owner: {
            **original(profile, owner), "VARIANT1_MAX_SNAPSHOT_STATE_BYTES": "1024",
        })
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        if loss != "checkpoint":
            with closing(sqlite3.connect(cells if loss == "cell" else ledger)) as db, db:
                event = ("INSERT ON kernel_cell_ledger" if loss == "cell"
                         else "UPDATE OF state ON astb_outer_tool_call WHEN NEW.state='succeeded'")
                db.execute(f"CREATE TRIGGER interrupt_recording BEFORE {event} BEGIN SELECT RAISE(ABORT,'fixture'); END")
        submit(ws, sid, "ticket", "once")
        start = frame(ws, "start")
        execution = frame(ws, "activity", event="tool:start")["call_id"]
        done = frame(ws, "done")
        assert loss in done["persistence_warning"].lower(), done
        assert done["status"] == ("ok" if loss == "checkpoint" else "error")
        frame(ws, "run:settled", **fence(start))
        if loss != "checkpoint":
            with closing(sqlite3.connect(cells if loss == "cell" else ledger)) as db, db:
                db.execute("DROP TRIGGER interrupt_recording")
        host.shutdown()
    for _ in range(2):
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            assert native_session(ws) == sid
            send(ws, sid, "chat:session:get", "show", id=sid)
            rows = frame(ws, "chat:session")["session"]["messages"]
            assert [r["text"] for r in rows] == ["once", done["text"]]
            send(ws, sid, "chat:execution:get", "verify", ticket_id="ticket",
                 call_ids=[execution], **fence(start))
            event = frame(ws, "chat:execution", request_id="verify")
            assert event["calls"][0]["state"] == ("succeeded" if loss == "checkpoint" else "unknown_effect")
            submit(ws, sid, "ticket", "once")
            assert frame(ws, "chat:execution", ticket_id="ticket")["submission"]["status"] == "settled"
            assert len(provider.calls) == (2 if loss == "checkpoint" else 1)
            assert (tmp_path / "effect").read_text() == "x"
            host.shutdown()
        with closing(sqlite3.connect(cells)) as db:
            assert db.execute("SELECT execution_id,status FROM kernel_cell_ledger").fetchall() == [
                (execution, "unknown_effect" if loss == "cell" else "ok")
            ]

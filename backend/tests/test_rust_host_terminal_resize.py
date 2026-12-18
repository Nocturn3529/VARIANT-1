"""Checked terminal resizing on the production host with an isolated PTY."""

import json
import secrets
import sqlite3
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing

import pytest

from tests.test_rust_host import BINARY, execution, frame, native_session, provider, running, submit
from tests.test_rust_host_windows import moved, open_window, pinned


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
OBSERVER = """
import os, time
from pathlib import Path

until = time.monotonic() + 45
while time.monotonic() < until:
    cols, rows = os.get_terminal_size(1)
    current = Path(f'size-{cols}-{rows}')
    if not current.exists():
        current.touch()
    time.sleep(.02)
"""


def observed(root, cols, rows):
    path = root / f"size-{cols}-{rows}"
    until = time.monotonic() + 5
    while time.monotonic() < until:
        if path.is_file():
            return
        time.sleep(.02)
    pytest.fail(f"Expected {cols}x{rows}, saw {list(root.glob('size-*'))}")


def opened(sock, chat, root, *, pipes=False):
    script = "import time; time.sleep(45)" if pipes else OBSERVER
    row = execution(sock, chat, "terminal:open", cwd=str(root), cols=100, rows=28,
                    argv=[sys.executable, "-I", "-B", "-S", "-u", "-c", script],
                    force_pipe_fallback=pipes)
    assert row["state"] == "running" and row["pid"] > 0 and row["revision"] > 0
    assert row["capabilities"]["true_pty"] is (not pipes)
    if not pipes:
        observed(root, 100, 28)
    return row


def inspect(sock, chat, enabled=True):
    data = execution(sock, chat, "execution:get", outcome="snapshot")
    assert data["guarded_controls"] is True and data["guarded_resize"] is enabled
    return data


def decision(row, cols=111, rows=33):
    return {"terminal_id": row["id"], "approved": True, "cols": cols, "rows": rows,
            "expected_pid": row["pid"], "expected_revision": row["revision"]}


def resize(sock, chat, args, *, accepted=True):
    request = secrets.token_hex(12)
    sock.send(json.dumps({"type": "terminal:resize", "chat_id": chat, "request_id": request, **args}))
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        reply = json.loads(sock.recv(timeout=max(.1, deadline - time.monotonic())))
        if reply.get("request_id") != request:
            continue
        assert reply["schema"] == "variant1.execution-command.v1"
        assert reply["operation"] == "resize" and reply["chat_id"] == chat
        if accepted is None:
            return reply
        if not accepted:
            assert reply["type"] == "terminal:rejected", (args, reply["type"], reply.get("result", {}).get("dimensions"))
            assert reply["reason_code"] and reply["error"]
            return reply
        assert reply["type"] == "terminal:accepted", reply
        row = reply["result"]
        assert row["id"] == args["terminal_id"] and row["chat_id"] == chat
        assert row["owner"]["kind"] == "chat" and row["owner"]["id"] == row["owner"]["scope"]["chat_id"] == chat
        assert row["state"] == "running" and row["pid"] == args["expected_pid"]
        assert row["dimensions"] == {"cols": args["cols"], "rows": args["rows"]}
        assert row["revision"] > args["expected_revision"]
        return row
    pytest.fail("Missing resize decision")


@pytest.mark.parametrize("mode", ["native", "native-trial"])
def test_reviewed_resize_changes_only_the_live_pty_and_rejects_stale_replay(tmp_path, mode):
    with running(tmp_path, mode=mode) as host, host.ws() as a, host.ws() as b:
        chat = native_session(a)
        assert native_session(b) == chat
        prior = opened(a, chat, tmp_path)
        proof = decision(prior)
        latest = resize(b, chat, proof)
        observed(tmp_path, 111, 33)
        for stale in (proof, decision(prior, 130, 40)):
            assert resize(a, chat, stale, accepted=False)["reason_code"] == "ExecutionConflict"
        snapshot = inspect(a, chat)
        row, = snapshot["terminals"]
        assert row["revision"] == latest["revision"] and row["dimensions"] == latest["dimensions"]
        assert [event["type"] for event in snapshot["events"] if "resize" in event["type"]] == [
            "terminal.resize_requested", "terminal.resized"]
        legacy = execution(a, chat, "terminal:resize", terminal_id=prior["id"], cols=98, rows=31)
        assert legacy["dimensions"] == {"cols": 98, "rows": 31}
        observed(tmp_path, 98, 31)
        assert resize(b, chat, decision(latest, 130, 40), accepted=False)["reason_code"] == "ExecutionConflict"
        assert not (tmp_path / "size-130-40").exists()
        host.shutdown()



def test_partial_invalid_and_unchanged_choices_never_fall_through_to_legacy(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as sock:
        chat = native_session(sock)
        row = opened(sock, chat, tmp_path)
        proof = decision(row)
        missing = [{k: v for k, v in proof.items() if k != field} for field in proof]
        denied = {"terminal_id": row["id"], "cols": 103, "rows": 28, "approved": False}
        for invalid in [denied, {**denied, "approved": True}, *missing,
                        {**proof, "approved": "true"}, {**proof, "approved": False},
                        {**proof, "expected_pid": row["pid"] + 1}, {**proof, "expected_revision": 0},
                        {**proof, "terminal_id": row["id"] + " "}, {**proof, "force": True},
                        {**proof, "rows": "25"}, {**proof, "cols": 78.0}, {**proof, "cols": True},
                        decision(row, 100, 28), decision(row, 1), decision(row, 1001),
                        decision(row, 50, 501), decision(row, 40, 0)]:
            refusal = resize(sock, chat, invalid, accepted=False)
            assert "outcome_unconfirmed" not in refusal
        record, = inspect(sock, chat)["terminals"]
        assert record["revision"] == row["revision"] and record["dimensions"] == row["dimensions"]
        latest = resize(sock, chat, decision(row, 100, 32))
        observed(tmp_path, 100, 32)
        execution(sock, chat, "terminal:close", terminal_id=row["id"], force=True)
        closed, = inspect(sock, chat)["terminals"]
        assert closed["state"] != "running" and closed["revision"] > latest["revision"]
        assert resize(sock, chat, decision(closed), accepted=False)
        pipe = opened(sock, chat, tmp_path, pipes=True)
        assert resize(sock, chat, decision(pipe), accepted=False)
        assert execution(sock, chat, "terminal:get", terminal_id=pipe["id"])["revision"] == pipe["revision"]
        host.shutdown()


def test_resize_follows_committed_owner_and_does_not_stop_the_chat_turn(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as main:
        chat = native_session(main)
        prior = opened(main, chat, tmp_path)
        with host.ws(pinned(chat)) as legacy:
            frame(legacy, "hello")
            inspect(legacy, chat, False)
            assert resize(legacy, chat, decision(prior), accepted=False)["reason_code"] == "window_not_owner"
        with host.ws(pinned(chat, view_handoff=1)) as child:
            token = open_window(child, chat)
            moved(main, child, chat, token)
            inspect(main, chat, False)
            assert resize(main, chat, decision(prior), accepted=False)["reason_code"] == "window_not_owner"
            row, = inspect(child, chat)["terminals"]
            submit(child, chat, "held", "hold")
            run = frame(child, "start", ticket_id="held")["run_id"]
            try:
                assert provider.hold.wait(4)
                resize(child, chat, decision(row))
                observed(tmp_path, 111, 33)
            finally:
                provider.release.set()
            frame(child, "done", run_id=run, durable=True, status="ok")
            frame(child, "run:settled", run_id=run)
            assert len(provider.calls) == 1
            moved(main, child, chat, token, "return", "returned")
        latest, = inspect(main, chat)["terminals"]
        resize(main, chat, decision(latest, 96, 33))
        observed(tmp_path, 96, 33)
        main.send('{"type":"chat:session:new","request_id":"next"}')
        other = frame(main, "chat:session")["navigation"]["effective_id"]
        previous, = inspect(main, chat, False)["terminals"]
        assert resize(main, chat, decision(previous), accepted=False)["reason_code"] == "window_not_owner"
        assert resize(main, other, decision(previous), accepted=False)["reason_code"] == "ExecutionScopeMismatch"
        host.shutdown()


def test_resize_storage_failure_after_pty_change_consumes_the_review_once(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as sock:
        chat = native_session(sock)
        prior = opened(sock, chat, tmp_path)
        proof = decision(prior)
        with closing(sqlite3.connect(tmp_path / "data/execution/execution.sqlite3")) as db:
            db.execute("""CREATE TRIGGER block_dimensions BEFORE UPDATE OF cols ON execution_terminal
                          BEGIN SELECT RAISE(ABORT, 'fixture storage refusal'); END""")
            refused = resize(sock, chat, proof, accepted=False)
            assert refused["outcome_unconfirmed"] is True
            assert refused["reason_code"] == "ExecutionOutcomeUnconfirmed"
            observed(tmp_path, 111, 33)
            db.execute("DROP TRIGGER block_dimensions")
        assert resize(sock, chat, proof, accepted=False)["reason_code"] == "ExecutionConflict"
        snapshot = inspect(sock, chat)
        assert [event["type"] for event in snapshot["events"] if "resize" in event["type"]] == [
            "terminal.resize_requested"]
        after, = snapshot["terminals"]
        assert after["revision"] > prior["revision"] and after["dimensions"] == prior["dimensions"]
        assert after["dimensions_unconfirmed"] is True and after["capabilities"]["resize"] is False
        read = execution(sock, chat, "terminal:get", terminal_id=after["id"])
        assert read["dimensions_unconfirmed"] is True and read["capabilities"]["resize"] is False
        denied = resize(sock, chat, decision(after, 99, 39), accepted=False)
        assert denied["outcome_unconfirmed"] is True
        assert inspect(sock, chat)["terminals"][0]["revision"] == after["revision"]
        execution(sock, chat, "terminal:close", terminal_id=after["id"], force=True)
        assert not (tmp_path / "size-99-39").exists()
        host.shutdown()



def test_concurrent_owners_cannot_both_consume_the_same_terminal_revision(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as first, host.ws() as second:
        chat = native_session(first)
        assert native_session(second) == chat
        row = opened(first, chat, tmp_path)
        with ThreadPoolExecutor(max_workers=2) as pool:
            futures = [pool.submit(resize, sock, chat, decision(row, cols, 25), accepted=None)
                       for sock, cols in ((first, 98), (second, 104))]
            replies = [future.result(timeout=12) for future in futures]
        accepted, = [reply["result"] for reply in replies if reply["type"] == "terminal:accepted"]
        refused, = [reply for reply in replies if reply["type"] == "terminal:rejected"]
        assert refused["reason_code"] == "ExecutionConflict"
        cols = accepted["dimensions"]["cols"]
        assert cols in (98, 104)
        observed(tmp_path, cols, 25)
        data = inspect(second, chat)
        assert [e["type"] for e in data["events"] if "resize" in e["type"]] == [
            "terminal.resize_requested", "terminal.resized"]
        assert data["terminals"][0]["dimensions"] == accepted["dimensions"]
        host.shutdown()



@pytest.mark.parametrize("family,operation", [("terminal", "close"), ("process", "stop")])
def test_other_controls_cannot_ignore_an_explicit_decline(tmp_path, family, operation):
    with running(tmp_path, mode="native") as host, host.ws() as sock:
        chat = native_session(sock)
        if family == "terminal":
            row = opened(sock, chat, tmp_path, pipes=True)
        else:
            row = execution(sock, chat, "process:start", cwd=str(tmp_path),
                            command=[sys.executable, "-I", "-S", "-c", "import time; time.sleep(45)"])
        args = {family + "_id": row["id"], "force": True}
        for extra in ({}, {"expected_pid": row["pid"], "expected_revision": row["revision"]}):
            key = secrets.token_hex(10)
            sock.send(json.dumps({"type": f"{family}:{operation}", "request_id": key, "chat_id": chat,
                                  "approved": False, **args, **extra}))
            reply = json.loads(sock.recv(timeout=6))
            assert reply["request_id"] == key and reply["chat_id"] == chat
            assert reply["type"] == f"{family}:rejected", reply["type"]
            assert reply["reason_code"] == "ExecutionValidationError"
        current = execution(sock, chat, f"{family}:get", **{family + "_id": row["id"]})
        assert current["state"] == "running" and current["revision"] == row["revision"]
        outcome = execution(sock, chat, f"{family}:{operation}", **args,
                            expected_pid=row["pid"], expected_revision=row["revision"])
        assert outcome["state"] == "terminated"
        host.shutdown()

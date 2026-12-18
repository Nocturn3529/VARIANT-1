"""Only the main window reviewing this exact cell or idle interpreter may act."""

import re
import sqlite3
from contextlib import closing
from uuid import uuid4

import pytest

from tests.test_rust_host import BINARY, frame, inventory, native_session, provider, running, worker_reply
from tests.test_rust_host_continuity import command, execute, new_chat
from tests.test_rust_host_kernel_controls import control, start_cell
from tests.test_rust_host_recent_cells import recent
from tests.test_rust_host_windows import moved, open_window, pinned, read


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def target(ws, chat, action):
    report = recent(ws, chat)
    data = report["control"]
    assert set(data) == {"action", "pid", "generation", "execution_id"}
    assert data["action"] == action and data["pid"] > 1 and data["generation"] > 0
    if action == "interrupt":
        assert re.fullmatch("[0-9a-f]{48}", data["execution_id"])
    else:
        assert data["execution_id"] == ""
    return {**data, "history_sequence": report["history_sequence"]}


def review(ws, chat, details, *, fail=False, request=None):
    reply = control(ws, chat, "kernel:cell:review", request or uuid4().hex, **details)
    assert reply["type"] == "kernel:cell:reviewed" and reply["chat_id"] == chat
    if fail:
        assert reply["ok"] is False and reply["error"] and "review" not in reply
        return None
    assert reply["ok"] is True, reply
    proof = reply["review"]["review_id"]
    assert re.fullmatch("[0-9a-f]{48}", proof)
    assert reply["review"] == {**details, "review_id": proof, "chat_id": chat,
        "schema": "variant1.kernel-cell-review.v1", "expires_in_ms": 30000}
    return proof


def confirm(ws, chat, details, proof, status=None, *, approved=True, request=None):
    reply = control(ws, chat, "kernel:cell:confirm", request or uuid4().hex,
                    **details, review_id=proof, approved=approved)
    assert reply["type"] == "kernel:cell:confirmed" and reply["chat_id"] == chat
    if status is None:
        assert reply["ok"] is False and reply["error"] and "result" not in reply, reply
    else:
        assert reply["ok"] is True and reply["result"] == {**details, "review_id": proof, "status": status}


def ready(ws, provider, chat):
    assert execute(ws, provider, chat, "first", "retained=41; print(retained)") == "41"
    observed = target(ws, chat, "restart")
    assert observed["history_sequence"] > 0
    return observed


def test_recent_refresh_never_creates_checkpoint_authority_or_writes_the_ledger(tmp_path, provider):
    ledger = tmp_path / "data/astb/kernel-cells.sqlite3"
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        with closing(sqlite3.connect(ledger.as_uri() + "?mode=ro", uri=True)) as observer:
            version = observer.execute("PRAGMA data_version").fetchone()
            for _ in range(2):
                report = recent(ws, chat)
                assert report["items"] == [] and "control" not in report
                assert not observer.execute(
                    "SELECT 1 FROM sqlite_master WHERE name='kernel_capsule_authority'"
                ).fetchone()
                assert observer.execute("PRAGMA data_version").fetchone() == version
            details = ready(ws, provider, chat)
            version = observer.execute("PRAGMA data_version").fetchone()
            for _ in range(2):
                assert target(ws, chat, "restart") == details
                assert observer.execute("PRAGMA data_version").fetchone() == version


def test_restart_review_expires_on_policy_edit_without_another_cell(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        details = ready(ws, provider, chat)
        proof = review(ws, chat, details)
        with host.ws() as other:
            assert native_session(other) == chat
            changed = command(other, chat, "continuity.set", restore_on_boot=True, expected_revision=0)
            assert changed["policy"]["override"]["revision"] == 1
        confirm(ws, chat, details, proof)
        assert target(ws, chat, "restart") == details
        assert execute(ws, provider, chat, "same", "print(retained+1)") == "42"


def test_main_restart_is_one_explicit_close_and_new_python_only_starts_on_demand(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = frame(ws, "hello", kernel_cell_review=True)["view_chat_id"]
        read(ws, chat, True)
        assert "control" not in recent(ws, chat)
        details = ready(ws, provider, chat)
        proof = review(ws, chat, details)
        confirm(ws, chat, details, proof, "declined", approved=False)
        confirm(ws, chat, details, proof)
        assert target(ws, chat, "restart") == details
        proof = review(ws, chat, details)
        confirm(ws, chat, details, proof, "closed")
        assert not inventory(ws)
        assert "control" not in recent(ws, chat)
        confirm(ws, chat, details, proof)
        assert not inventory(ws) and len(provider.calls) == 2
        assert execute(ws, provider, chat, "later", "print(42)") == "42"
        fresh = target(ws, chat, "restart")
        assert fresh["generation"] > details["generation"]
        review(ws, chat, details, fail=True)
        assert target(ws, chat, "restart") == fresh


def test_fresh_review_cannot_be_rebound_or_reused_after_failed_decision(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        details = ready(ws, provider, chat)
        for delta in (
            {"generation": details["generation"] + 1}, {"pid": details["pid"] + 1},
            {"history_sequence": 0}, {"execution_id": "a" * 48}, {"action": "interrupt"},
            {"session_id": chat}, {"labels": True},
        ):
            modified = {**details, **delta}
            review(ws, chat, modified, fail=True)
            proof = review(ws, chat, details)
            confirm(ws, chat, modified, proof)
            confirm(ws, chat, details, proof)
        token = uuid4().hex
        confirm(ws, chat, details, review(ws, chat, details, request=token), request=token)
        confirm(ws, chat, details, review(ws, chat, details), approved="true")
        old = review(ws, chat, details)
        replacement = review(ws, chat, details)
        confirm(ws, chat, details, old)
        confirm(ws, chat, details, replacement)
        proof = review(ws, chat, details)
        assert target(ws, chat, "restart") == details
        confirm(ws, chat, details, proof)
        assert execute(ws, provider, chat, "unchanged", "print(retained+1)") == "42"


def test_review_tied_to_socket_view_generation_and_cell_head(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as owner, host.ws() as second:
        chat = native_session(owner)
        assert native_session(second) == chat
        details = ready(owner, provider, chat)
        proof = review(owner, chat, details)
        confirm(second, chat, details, proof)
        assert execute(second, provider, chat, "other", "print(retained+1)") == "42"
        confirm(owner, chat, details, proof)
        after = target(owner, chat, "restart")
        assert after["generation"] == details["generation"]
        assert after["pid"] == details["pid"] and after["history_sequence"] > details["history_sequence"]
        proof = review(owner, chat, after)
        with host.ws(pinned(chat, view_handoff=1)) as child:
            key = open_window(child, chat)
            moved(owner, child, chat, key)
            review(child, chat, after, fail=True)
            review(second, chat, after, fail=True)
            moved(child, owner, chat, key, "return", "back")
        confirm(owner, chat, after, proof)
        proof = review(owner, chat, after)
        assert new_chat(owner) != chat
        read(owner, chat, True)
        confirm(owner, chat, after, proof)
        assert target(owner, chat, "restart") == after
        host.shutdown()

    with running(tmp_path, mode="native-trial") as host, host.ws() as trial:
        current = frame(trial, "hello", kernel_cell_review=False)["view_chat_id"]
        read(trial, current, True)
        review(trial, current, details, fail=True)


def test_only_originating_window_can_request_interrupt_of_reviewed_cell(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as other:
        chat = native_session(ws)
        assert native_session(other) == chat
        run, generation, execution = start_cell(tmp_path, ws, provider, chat)
        try:
            details = target(ws, chat, "interrupt")
            assert (details["generation"], details["execution_id"]) == (generation, execution)
            assert "control" not in recent(other, chat)
            review(other, chat, details, fail=True)
            review(ws, chat, {**details, "execution_id": "f" * 48}, fail=True)
            review(ws, chat, {**details, "action": "restart", "execution_id": ""}, fail=True)
            proof = review(ws, chat, details)
            confirm(other, chat, details, proof)
            confirm(ws, chat, details, proof, "requested")
            confirm(ws, chat, details, proof)
            frame(ws, "done", run_id=run)
        finally:
            (tmp_path / "continue").touch()


def test_stale_interrupt_does_not_close_the_idle_interpreter(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        run, _, _ = start_cell(tmp_path, ws, provider, chat)
        try:
            details = target(ws, chat, "interrupt")
            proof = review(ws, chat, details)
        finally:
            (tmp_path / "continue").touch()
        frame(ws, "done", run_id=run, status="ok")
        frame(ws, "run:settled", run_id=run, durable=True)
        assert worker_reply(provider)["text"].strip() == "continued"
        confirm(ws, chat, details, proof)
        current = target(ws, chat, "restart")
        assert (current["pid"], current["generation"]) == (details["pid"], details["generation"])
        assert len(provider.calls) == 2

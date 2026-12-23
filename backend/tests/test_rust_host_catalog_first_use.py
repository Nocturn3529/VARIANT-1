"""Review the Python tool catalog once before using a native-created chat."""

import json

import pytest

from session_runtime import SessionRuntimeRepository
from tests.test_rust_host import BINARY, frame, native_session, provider, running, submit
from tests.test_rust_host_input import send
from tests.test_rust_host_input_handoff import DB, queue as snapshot
from tests.test_rust_host_profile_handoff import open_profile
from tests.test_rust_host_queue_rollback import interrupt

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def setup(ws, sid):
    ws.send(json.dumps({"type": "chat:runtime:get", "request_id": "review", "id": sid}))
    runtime = frame(ws, "chat:runtime", request_id="review")["runtime"]
    assert runtime["native_handoff_required"] is True, runtime.get("mutation_reason")
    review = runtime["native_handoff"]
    assert review["required"] and review["recoverable"] and review["catalog_release_id"] == ""
    return {
        "type": "chat:runtime:action", "action": "recover_native_handoff", "confirm": True,
        "request_id": "choose", "id": sid, "expected_native_clear_nonce": review["clear_nonce"],
        "expected_release_id": review["catalog_release_id"], "expected_runtime_version": review["runtime_version"],
    }


def approve(ws, action):
    ws.send(json.dumps(action))
    result = frame(ws, "chat:runtime:action:done", request_id=action["request_id"])["outcome"]
    assert result["native_clear_acknowledged"] is True and result["catalog_release_id"]
    assert result["mount_revision"] == result["kernel_generation"] == 1
    ws.send(json.dumps(action))
    frame(ws, "chat:runtime:action:rejected", request_id="choose")


def test_python_can_continue_only_the_chosen_unclaimed_ticket(tmp_path, provider, monkeypatch):
    sid = interrupt(tmp_path, provider)
    ledger = SessionRuntimeRepository(str(tmp_path / DB))
    active = ledger.get_ticket("started")
    with open_profile(tmp_path, "adapter", monkeypatch) as (ws, session):
        assert session["id"] == sid
        parked = snapshot(ws, sid)
        pending = setup(ws, sid)
        send(ws, sid, "chat:queue:continue", "early", ticket_id="still-waiting",
             expected_revision=parked["revision"])
        denied = frame(ws, "chat:queue_result", request_id="early")
        assert not denied["accepted"] and denied["error"] == "native_handoff_required"
        assert snapshot(ws, sid) == parked
        assert len(provider.calls) == 2
        approve(ws, pending)
        assert snapshot(ws, sid) == parked
        assert len(provider.calls) == 2
        send(ws, sid, "chat:queue:continue", "reviewed", ticket_id="still-waiting",
             expected_revision=parked["revision"])
        receipt = frame(ws, "chat:queue_result", request_id="reviewed")
        assert receipt["accepted"], receipt
        start = frame(ws, "start", ticket_id="still-waiting")
        done = frame(ws, "done", run_id=start["run_id"])
        assert done.get("status") == "ok" and done.get("durable"), (done.get("text"), sorted(done))
        frame(ws, "run:settled", run_id=start["run_id"])
        send(ws, sid, "chat:queue:continue", "duplicate", ticket_id="still-waiting",
             expected_revision=parked["revision"])
        frame(ws, "chat:queue_result", accepted=False, request_id="duplicate")
        assert ledger.get_ticket("started") == active
    assert len(provider.calls) == 3
    prompts = [row["content"] for row in provider.calls[-1]["messages"] if row["role"] == "user"]
    assert sum(body.splitlines().count("still-waiting") for body in prompts) == 1, [body[-90:] for body in prompts]
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        assert ledger.get_ticket("started").error == "interrupted_before_settlement"
        assert ledger.get_ticket("still-waiting").state == "completed"
        assert not snapshot(ws, sid)["items"]
        assert len(provider.calls) == 3
        host.shutdown()


def test_review_belongs_to_the_running_python_host_and_one_chat(tmp_path, provider, monkeypatch):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "original", "local turn")
        frame(ws, "run:settled", status="ok")
        host.shutdown()
    with open_profile(tmp_path, "adapter", monkeypatch) as (ws, session):
        assert session["id"] == sid
        prior = setup(ws, sid)
        submit(ws, sid, "next", "only after review")
        frame(ws, "chat:rejected", ticket_id="next", error="native_handoff_required")
        assert len(provider.calls) == 1
    with open_profile(tmp_path, "adapter", monkeypatch) as (ws, session):
        assert session["id"] == sid and len(session["messages"]) == 2
        ws.send(json.dumps(prior))
        frame(ws, "chat:runtime:action:rejected", request_id="choose", error="witness_mismatch")
        proof = setup(ws, sid)
        assert proof["expected_native_clear_nonce"] != prior["expected_native_clear_nonce"]
        approve(ws, proof)
        assert len(provider.calls) == 1
        submit(ws, sid, "next", "only after review")
        frame(ws, "done", status="ok", durable=True, ticket_id="next")
        frame(ws, "run:settled")
        assert len(provider.calls) == 2
    with open_profile(tmp_path, "adapter", monkeypatch) as (ws, session):
        assert [m["text"] for m in session["messages"] if m["role"] == "user"] == ["local turn", "only after review"]
        assert len(provider.calls) == 2

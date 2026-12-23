"""Reopen a saved chat across distinct native host invocations."""

from contextlib import contextmanager
import json

import pytest

from tests.host import test_host as hosts
from tests.host.test_host import BINARY, ROOT, environment, frame, provider, running, submit
from tests.tools.test_catalog_controls import catalog, control
from tests.packaging.test_packaged import WORKER, bundle, copy_package


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


@contextmanager
def open_profile(profile, mode, monkeypatch):
    with monkeypatch.context() as scope:
        if mode == "source":
            scope.setattr(hosts, "BINARY", BINARY)
            scope.setattr(hosts, "ROOT", ROOT)
            scope.setattr(hosts, "environment", environment)
            mode = None
        with running(profile, mode=mode) as host:
            with host.ws() as ws:
                frame(ws, "hello")
                ws.send('{"type":"chat:sessions"}')
                chat = frame(ws, "chat:sessions")["active_id"]
                ws.send(json.dumps({"type": "chat:session:get", "id": chat}))
                yield ws, frame(ws, "chat:session")["session"]
            host.shutdown()


def review(ws, sid, index):
    before = catalog(ws)
    assert before["rebase_required"] is True
    reason = before["rebase_hint"]["reason"]
    assert reason == ("stale_catalog_release" if index == 1 else "legacy_catalog_changed")
    ticket = f"review-{index}"
    submit(ws, sid, ticket, "do not submit until reviewed")
    refusal = frame(ws, "chat:rejected", ticket_id=ticket)
    assert refusal["error"] == ("catalog_update_required" if index == 1 else "catalog_repair_required")
    assert "Context → Tools" in refusal["text"]
    assert catalog(ws)["mount_revision"] == before["mount_revision"]
    if index == 3:
        control(ws, sid, before, "rebase", expected_rebase_reason="stale_catalog_release")
        assert catalog(ws)["rebase_required"] is True
    receipt = control(ws, sid, before, "rebase", ok=True, expected_rebase_reason=reason)
    assert receipt["changed"]
    assert not catalog(ws)["rebase_required"]


def switch_twice(profile, monkeypatch, provider):
    transcript = []
    sid = None
    for index, mode in enumerate(("source", "native", "source", "native")):
        with open_profile(profile, mode, monkeypatch) as (ws, session):
            if sid is None:
                sid = session["id"]
            assert session["id"] == sid
            assert [(item["role"], item["text"]) for item in session["messages"]] == transcript
            if mode == "native":
                assert session["model_route"]["model"] == "test-A"
                assert catalog(ws)["rebase_required"] is False
            if index:
                previous = f"turn-{index-1}"
                submit(ws, sid, previous, "different request")
                assert frame(ws, "chat:rejected", ticket_id=previous)["error"] == "submission_ticket_conflict"
            assert len(provider.calls) == index
            text = f"conversation Ω {index}"
            ticket = f"turn-{index}"
            submit(ws, sid, ticket, text)
            run = frame(ws, "start", ticket_id=ticket)["run_id"]
            reply = frame(ws, "done", run_id=run, durable=True, status="ok")
            assert reply["text"] == "Answer from test-A"
            frame(ws, "run:settled", run_id=run)
            transcript.extend([("user", text), ("assistant", reply["text"])])
            assert len(provider.calls) == index + 1
    with open_profile(profile, "source", monkeypatch) as (_, session):
        assert session["id"] == sid
        assert [(item["role"], item["text"]) for item in session["messages"]] == transcript
    assert len(provider.calls) == 4


def test_source_handoff_keeps_transcript_and_admissions(tmp_path, provider, monkeypatch):
    switch_twice(tmp_path, monkeypatch, provider)


@pytest.mark.skipif(not WORKER, reason="requires a frozen CPython worker")
def test_relocated_handoff_keeps_transcript_and_admissions(tmp_path, provider, monkeypatch, bundle):
    app, _, worker = bundle
    copy_package(worker)
    assert not (app / "worker").exists()
    assert not (app / "backend").exists()
    switch_twice(tmp_path, monkeypatch, provider)

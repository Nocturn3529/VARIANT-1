"""An operator-reviewed trial on a disposable Electron checkout and a separate profile."""

import shutil

import pytest

from tests.test_rust_host import BINARY, finish, frame, provider, submit
from tests.test_rust_host_development_copy import _run
from tests.test_rust_host_profile_check import snapshot
from tests.test_rust_host_profile_handoff import open_profile, review
from tests.test_rust_host_profile_trial import TRIAL, _jobs
from tests.test_rust_host_profile_work import _leased


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


def seed(tmp_path, monkeypatch):
    source = tmp_path / "development"
    trial = tmp_path / "trial Ω"
    source.mkdir()
    shutil.copytree(tmp_path / "config", source / "config")
    (source / "main.js").write_text("private-sentinel")
    with open_profile(source, "adapter", monkeypatch) as (ws, session):
        sid = session["id"]
        submit(ws, sid, "prior", "Original user message")
        started = frame(ws, "start", ticket_id="prior")
        frame(ws, "done", run_id=started["run_id"], durable=True, status="ok")
        frame(ws, "run:settled", run_id=started["run_id"])
    return source, trial, sid


def copy_trial(source, trial):
    _run(source, "check", "--verify-upgrade")
    copied = _run(source, "copy", trial)
    assert not (trial / "main.js").exists()
    comparison = _run(source, "check", "--verify-copy", trial, "--verify-upgrade")
    assert comparison["verified_copy"] == copied["verified_copy"]
    return comparison


def check_chat(session, sid, prompts):
    assert session["id"] == sid
    assert [item["text"] for item in session["messages"] if item["role"] == "user"] == prompts
    assert [item["text"] for item in session["messages"] if item["role"] == "assistant"] == [
        "Answer from test-A"
    ] * len(prompts)


def test_real_trial_keeps_the_original_and_returns_to_python_once(tmp_path, provider, monkeypatch):
    source, trial, sid = seed(tmp_path, monkeypatch)
    marker = tmp_path / "operator-action"
    before = snapshot(source)
    copy_trial(source, trial)
    prior = ["Original user message"]
    prompts = [*prior, "Run the fixture"]
    with open_profile(trial, TRIAL, monkeypatch) as (ws, session):
        check_chat(session, sid, prior)
        review(ws, sid, 1)
        assert len(provider.calls) == 1
        provider.tool = {"code": f"with open({str(marker)!r}, 'a') as f: f.write('x')"}
        submit(ws, sid, "reviewed", prompts[-1])
        assert finish(ws, sid, "reviewed") == "Answer from test-A"
    provider.tool = None
    assert marker.read_text() == "x" and len(provider.calls) == 3
    for mode in (TRIAL, "adapter"):
        with open_profile(trial, mode, monkeypatch) as (ws, session):
            check_chat(session, sid, prompts)
            for ticket in ("prior", "reviewed"):
                submit(ws, sid, ticket, "different request")
                frame(ws, "chat:rejected", ticket_id=ticket, error="submission_ticket_conflict")
        report = _run(source, "check", "--verify-history", trial, "--verify-upgrade")
        assert report["verified_history"]["extended_branches"] == 1
        assert report["verified_receipts"]["run_settlements"] == 1
        assert report["verified_receipts"]["budget_charges"] == 1
        assert snapshot(source) == before
        assert marker.read_text() == "x" and len(provider.calls) == 3


def test_prior_job_leases_are_paused_during_a_reviewed_turn(tmp_path, provider, monkeypatch):
    source, trial, sid = seed(tmp_path, monkeypatch)
    _leased(source)
    before = snapshot(source)
    assert "startup_automation_jobs" in copy_trial(source, trial)["warnings"]
    leases = _jobs(trial)
    assert len(leases) == 2
    with open_profile(trial, TRIAL, monkeypatch) as (ws, session):
        assert session["id"] == sid
        review(ws, sid, 1)
        submit(ws, sid, "reviewed", "Only my new turn")
        assert finish(ws, sid, "reviewed") == "Answer from test-A"
    assert _jobs(trial) == leases
    report = _run(source, "check", "--verify-history", trial)
    assert report["verified_history"]["extended_branches"] == 1
    assert len(provider.calls) == 2 and snapshot(source) == before

"""Opening a copied profile can test an interactive chat without dispatching old work."""

from contextlib import closing
import json
import sqlite3
import time

import psutil
import pytest

from tests.host import test_host as hosts
from tests.host.test_host import BINARY, frame, native_session, provider, running, submit
from tests.chat.test_commands import utility
from tests.models.test_inference import ask, wait_ready, warm_profile
from tests.models.test_local import simulator
from tests.profiles.test_profile_check import check, snapshot
from tests.profiles.test_profile_copy import transfer
from tests.profiles.test_profile_work import _leased

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
TRIAL = "native-trial"


def _jobs(profile):
    with closing(sqlite3.connect(profile / "data/work/work.sqlite3")) as db:
        return db.execute("SELECT * FROM work_job ORDER BY job_id").fetchall()


def _job_events(profile):
    with closing(sqlite3.connect(profile / "data/work/work.sqlite3")) as db:
        return db.execute("""
            SELECT aggregate_id, aggregate_version, event_type FROM work_event
            WHERE aggregate_kind='job' ORDER BY sequence
        """).fetchall()


def test_trial_keeps_prior_leases_paused_across_relaunch(tmp_path, monkeypatch):
    source = tmp_path.resolve() / "original"
    copy = source.parent / "copy Ω"
    discovery = source.parent / "no-peer-discovery"
    _leased(source)
    before = snapshot(source)
    assert "startup_automation_jobs" in transfer(source, copy)["warnings"]
    original = _jobs(copy)
    events = _job_events(copy)
    assert len(original) == 2
    prior = hosts.environment

    def flags(*args):
        return {**prior(*args), "VARIANT1_RUST_PEER_DISCOVERY": str(discovery),
                "VARIANT1_RUST_MESSAGING_PLUGINS": "unavailable"}

    with monkeypatch.context() as context:
        context.setattr(hosts, "environment", flags)
        for index in range(2):
            with running(copy, mode=TRIAL) as host:
                state = host.call("GET", "/health").json()
                assert state["work"] == {"ready": False, "scheduler_running": False, "trial_profile": True}
                assert state["coding"]["status"] == "paused"
                with host.ws() as ws:
                    frame(ws, "hello", service_runtime="native", trial_profile=True)
                    ws.send('{"type":"chat:sessions"}')
                    sid = frame(ws, "chat:sessions")["active_id"]
                    ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
                    assert frame(ws, "chat:session")["session"]["id"] == sid
                    utility(ws, sid, f"test-{index}", "/remember")
                    with host.ws("&view_role=detached_chat&view_chat_id=" + sid) as other:
                        frame(other, "hello", view_role="detached_chat", trial_profile=True)
                assert not psutil.Process(host.proc.pid).children()
                host.shutdown()
            assert not discovery.exists()
            assert _jobs(copy) == original
            assert _job_events(copy) == events
            assert snapshot(source) == before
    assert check(copy, upgrade=True)["work_recovery"]["recovered_jobs"] == 2
    with running(copy, mode="native") as host:
        work = host.call("GET", "/health").json()["work"]
        assert work["ready"] and work["scheduler_running"]
        host.shutdown()
    recovered = _job_events(copy)
    assert recovered[:len(events)] == events
    assert ("job_leased", 3, "job.lease_recovered") in recovered
    assert ("job_running", 4, "job.unknown_effect") in recovered
    assert snapshot(source) == before


def test_trial_lists_saved_tasks_but_only_an_interactive_submission_calls_the_model(tmp_path, provider):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            ws.send(json.dumps({"type": "automation:add", "name": "Demo", "prompt": "scheduled test",
                                "trigger": {"type": "interval", "seconds": 3600},
                                "request_id": "add", "create_request_id": "create"}))
            task = frame(ws, "automation:accepted", action="add")["id"]
        host.shutdown()
    tasks = tmp_path / "config/automations.json"
    scheduled = json.loads(tasks.read_bytes())
    scheduled["tasks"][0]["schedule_started_at"] = 1
    tasks.write_text(json.dumps(scheduled), encoding="utf-8")
    saved = tasks.read_bytes()
    jobs = _jobs(tmp_path)
    with running(tmp_path, mode=TRIAL) as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            ws.send('{"type":"automation:list"}')
            assert [row["id"] for row in frame(ws, "automations")["items"]] == [task]
            for action in ("run", "update", "delete"):
                ws.send(json.dumps({"type": "automation:" + action, "id": task, "request_id": action}))
                frame(ws, "automation:error", request_id=action, action=action, error="trial_profile")
            assert not provider.calls
            submit(ws, sid, "interactive", "Only my explicit chat turn")
            assert frame(ws, "done", session_id=sid)["text"] == "Answer from test-A"
            frame(ws, "run:settled", ticket_id="interactive", settled=True)
        host.shutdown()
    assert len(provider.calls) == 1
    assert tasks.read_bytes() == saved
    assert _jobs(tmp_path) == jobs
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            ws.send('{"type":"automation:list"}')
            frame(ws, "automations")
            until = time.monotonic() + 12
            while len(provider.calls) == 1 and time.monotonic() < until:
                time.sleep(.05)
            assert len(provider.calls) == 2
        host.shutdown()
    assert len(_jobs(tmp_path)) == len(jobs) + 1


def test_trial_skips_saved_local_prewarm_and_retains_the_preference(tmp_path, simulator):
    _, _, config = warm_profile(tmp_path, simulator, mode="local", enabled=True)
    saved = config.read_bytes()
    with running(tmp_path, mode=TRIAL) as host:
        with host.ws() as ws:
            native_session(ws)
            assert ask(ws, "config:get", "config")["local_prewarm"]
            assert wait_ready(ws, False)["ready"] is False
            assert not psutil.Process(host.proc.pid).children()
        host.shutdown()
    assert config.read_bytes() == saved
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            assert wait_ready(ws, True)["pid"] > 0
        host.shutdown()

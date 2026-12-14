"""Real native task admission and recovery through an isolated Python work store."""

import json

import pytest

from tests.test_rust_host import BINARY, automation_result, frame, native_session, provider, running
from tests.test_rust_host_profile_trial import TRIAL, _jobs
from tests.test_rust_host_webhooks import create
from work_fabric.service import WorkService


requires_host = pytest.mark.skipif(not BINARY, reason="requires a Rust host")


@requires_host
def test_trial_webhook_does_not_reserve_a_key_or_defer_dispatch_to_normal_start(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        task = create(ws)
    document = tmp_path / "config/automations.json"
    original = document.read_bytes()
    prior = _jobs(tmp_path)
    path = "/hook/" + task["webhook_token"]
    headers = {"Idempotency-Key": "across-starts"}
    with running(tmp_path, mode=TRIAL) as host:
        assert host.call("POST", path, headers=headers, content=b"trial").status_code == 503
        host.shutdown()
    assert _jobs(tmp_path) == prior
    assert document.read_bytes() == original
    assert not provider.calls
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        assert _jobs(tmp_path) == prior
        assert not provider.calls
        result = host.call("POST", path, headers=headers, content=b"normal")
        assert result.status_code == 202
        job = result.json()["work_job_id"]
        assert automation_result(ws, task["id"], job)["status"] == "ok"
    with running(tmp_path, mode="native") as host:
        assert host.call("POST", path, headers=headers, content=b"normal").json() == result.json()
        host.shutdown()
    assert len(provider.calls) == 1


@requires_host
@pytest.mark.parametrize("cancel", [False, True])
def test_python_recovery_preserves_interrupted_native_automation_as_unknown(tmp_path, provider, cancel):
    def block(_):
        provider.hold.set()
        provider.release.wait(15)

    provider.tool = block
    try:
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            native_session(ws)
            task = create(ws)
            request = {"type": "automation:run", "id": task["id"], "request_id": "one"}
            ws.send(json.dumps(request))
            job = frame(ws, "automation:accepted", action="run")["job_id"]
            assert provider.hold.wait(8)
            host.proc.kill()
            host.proc.wait(timeout=8)
    finally:
        provider.release.set()
    assert len(provider.calls) == 1
    store = WorkService.open(str(tmp_path / "data/work/work.sqlite3"), worker_id="handoff").repository
    current = store.require_job(job)
    assert current.status == "running" and current.attempt == 1
    assert current.progress["native_automation_started"] is True
    if cancel:
        requested = store.request_job_cancel(job, reason="interrupted on shutdown")
        assert requested.cancel_requested and requested.status == "running"
    expiry = current.lease_expires_at + 1
    (recovered,) = store.recover_expired_job_leases(now=expiry)
    assert recovered.status == "unknown_effect"
    assert recovered.cancel_requested is cancel
    assert recovered.progress == current.progress
    assert store.recover_expired_job_leases(now=expiry + 1) == []
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        ws.send(json.dumps(request))
        receipt = frame(ws, "automation:accepted", action="run")
        assert receipt["job_id"] == job and receipt["status"] == "unknown_effect"
    assert len(provider.calls) == 1


@pytest.mark.parametrize(("kind", "started", "cancel", "expected"), [
    ("automation.execute.v1", True, True, "unknown_effect"),
    ("automation.execute.v1", True, False, "unknown_effect"),
    ("automation.execute.v1", False, True, "cancelled"),
    ("automation.execute.v1", False, False, "queued"),
    ("automation.execute.v1", "yes", False, "queued"),
    ("another.kind", True, False, "queued"),
])
def test_only_native_started_automation_overrides_the_saved_retry_policy(
    tmp_path, kind, started, cancel, expected,
):
    path = str(tmp_path / "work.sqlite3")
    work = WorkService.open(path, worker_id="starter")
    job = work.jobs.create(
        kind, owner_kind="automation", owner_id="task", available_at=1,
        max_attempts=3, retry_policy={"on_lease_expiry": "retry"},
    )
    lease = work.repository.lease_next_job("prior", now=10, lease_ttl_s=2)
    assert lease.job_id == job.job_id
    args = dict(lease_owner=lease.lease_owner, lease_epoch=lease.lease_epoch, now=10)
    work.repository.start_job(job.job_id, **args)
    work.repository.update_job_progress(job.job_id, {"native_automation_started": started}, **args)
    if cancel:
        work.repository.request_job_cancel(job.job_id)
    reopened = WorkService.open(path, worker_id="recovery")
    result = reopened.recovery.run_once(now=20)
    assert result.recovered_jobs == 1
    assert result.unknown_effect_jobs == int(expected == "unknown_effect")
    assert reopened.jobs.require(job.job_id).status == expected
    assert reopened.recovery.run_once(now=21).recovered_jobs == 0
    if expected == "unknown_effect":
        assert reopened.repository.lease_next_job("again", now=22) is None
        events = reopened.repository.list_events(aggregate_id=job.job_id)
        assert events[-1].event_type == "job.unknown_effect"

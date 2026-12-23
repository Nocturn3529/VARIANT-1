"""Recovery must distinguish an unused lease from an interrupted runtime change."""

import asyncio
import sqlite3
from contextlib import closing

import pytest

from model_runtime.runtime_installer import RUNTIME_INSTALL_JOB
from tests.test_runtime_install_handoff import NATIVE, PLAN, TARGET, open_profile, requires_native
from tests.test_rust_host import native_session, running
from tests.test_rust_host_inference import ask
from tests.test_rust_host_profile_check import check


def queued(work, kind=RUNTIME_INSTALL_JOB):
    return work.jobs.create(
        kind, owner_kind="inference_runtime", owner_id=TARGET, input_manifest=PLAN,
        max_attempts=2, retry_policy={"on_lease_expiry": "retry"},
    ).job_id


def expire(work, job_id, stage):
    lease = work.repository.lease_next_job("previous")
    assert lease.job_id == job_id and lease.attempt == 1
    if stage != "leased":
        access = {"lease_owner": "previous", "lease_epoch": lease.lease_epoch}
        work.repository.start_job(job_id, **access)
        work.repository.update_job_progress(job_id, {"step": "synthetic"}, **access)
        if stage == "cancelling":
            work.repository.request_job_cancel(job_id)
    with closing(sqlite3.connect(work.repository.path)) as db, db:
        db.execute("UPDATE work_job SET lease_expires_at=1 WHERE job_id=?", (job_id,))


def recover(root, via):
    if via == "native":
        with running(root, mode="native") as host, host.ws() as ws:
            native_session(ws)
            return ask(ws, "inference:install:jobs")["items"][0]
    else:
        open_profile(root)[0].recovery.run_once()


def stub(installer, calls, *, fails=False):
    def target(key):
        calls.append(("target", key))
        return {"runtime_id": "llamacpp", "id": TARGET, "label": "Fixture", "manageable": True}

    async def run(job, current):
        calls.append((job["operation"], current["id"]))
        if fails:
            raise RuntimeError("synthetic failure")

    installer.target = target
    installer._run_job = run


async def dispatch(work):
    try:
        count = await work.scheduler.run_once()
        for _ in range(200):
            if not work.scheduler.active_count:
                return count
            await asyncio.sleep(0.01)
        pytest.fail("fixture handler did not settle")
    finally:
        await work.shutdown()


@pytest.mark.parametrize("via", ["python", pytest.param("native", marks=requires_native)])
@pytest.mark.parametrize("kind", [RUNTIME_INSTALL_JOB, NATIVE])
@pytest.mark.parametrize("stage", ["running", "cancelling"])
def test_interrupted_runtime_change_is_not_repeated_on_return(tmp_path, via, kind, stage):
    previous, _ = open_profile(tmp_path)
    job = queued(previous, kind)
    expire(previous, job, stage)
    native = recover(tmp_path, via)
    work, installer = open_profile(tmp_path)
    calls = []
    stub(installer, calls)
    assert asyncio.run(dispatch(work)) == 0
    assert not calls
    settled = work.jobs.require(job)
    assert settled.status == "unknown_effect" and settled.attempt == 1
    assert settled.cancel_requested == (stage == "cancelling")
    assert settled.progress == {"step": "synthetic"}
    assert work.repository.list_events(aggregate_id=job)[-1].event_type == "job.unknown_effect"
    [python] = installer.jobs_snapshot()["items"]
    for row in [python, native] if via == "native" else [python]:
        assert row["id"] == job and row["status"] == "error" and row["outcome_unconfirmed"] is True
        assert row["step"] == row["error"] == python["error"] and "unconfirmed" in row["error"]
    assert not work.repository.recover_expired_job_leases()
    assert work.jobs.require(job) == settled


@pytest.mark.parametrize("via", ["python", pytest.param("native", marks=requires_native)])
def test_an_unused_installation_lease_still_allows_one_execution(tmp_path, via):
    previous, _ = open_profile(tmp_path)
    job = queued(previous)
    expire(previous, job, "leased")
    recover(tmp_path, via)
    work, installer = open_profile(tmp_path)
    calls = []
    stub(installer, calls)
    assert asyncio.run(dispatch(work)) == 1
    assert calls == [("target", TARGET), ("install", TARGET)]
    assert work.jobs.require(job).status == "succeeded"
    assert work.jobs.require(job).attempt == 1


def test_previously_requeued_installer_does_not_even_discover_targets(tmp_path):
    work, installer = open_profile(tmp_path)
    job = queued(work)
    with closing(sqlite3.connect(work.repository.path)) as db, db:
        db.execute("UPDATE work_job SET attempt=1,lease_epoch=1 WHERE job_id=?", (job,))
    calls = []
    stub(installer, calls)
    assert asyncio.run(dispatch(work)) == 1
    assert not calls
    assert work.jobs.require(job).status == "unknown_effect"


def test_a_failed_installation_requires_a_fresh_user_request(tmp_path):
    work, installer = open_profile(tmp_path)
    calls = []
    stub(installer, calls, fails=True)
    first = installer.start(**PLAN)["id"]
    assert asyncio.run(dispatch(work)) == 1
    assert work.jobs.require(first).status == "failed"
    assert "outcome_unconfirmed" not in installer.jobs_snapshot()["items"][0]
    work, installer = open_profile(tmp_path)
    stub(installer, calls)
    second = installer.start(**PLAN)["id"]
    assert first != second and asyncio.run(dispatch(work)) == 1
    assert work.jobs.require(second).status == "succeeded"
    assert "outcome_unconfirmed" not in installer.jobs_snapshot()["items"][0]
    assert calls.count(("install", TARGET)) == 2


@requires_native
def test_upgrade_warns_before_recovery_and_trial_does_not_take_the_lease(tmp_path):
    root = tmp_path.resolve() / "profile"
    work, _ = open_profile(root)
    job = queued(work)
    expire(work, job, "running")
    previous = work.jobs.require(job)
    report = check(root, upgrade=True)
    assert "uncertain_effects" in report["warnings"]
    assert report["work_recovery"]["unknown_effect_jobs"] == 1
    assert report["work_recovery"]["queued_jobs"] == 0
    with running(root, mode="native-trial") as host, host.ws() as ws:
        native_session(ws)
    assert work.jobs.require(job) == previous
    recover(root, "native")
    assert work.jobs.require(job).status == "unknown_effect"


def test_confirmed_runtime_cancellation_survives_recovery(tmp_path):
    work, installer = open_profile(tmp_path)
    job = queued(work)
    lease = work.repository.lease_next_job("active")
    access = {"lease_owner": "active", "lease_epoch": lease.lease_epoch}
    work.repository.start_job(job, **access)
    assert asyncio.run(installer.cancel(job))
    confirmed = work.repository.acknowledge_job_cancel(job, **access)
    assert confirmed.status == "cancelled"
    assert not work.repository.recover_expired_job_leases(now=lease.lease_expires_at + 1)
    assert work.jobs.require(job) == confirmed

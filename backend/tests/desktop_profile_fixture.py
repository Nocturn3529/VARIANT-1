"""Add files and a reserved automation retry only to the desktop's synthetic test profiles."""

import shutil
import time

from artifacts import ContentAddressedArtifactStore
from work_fabric.service import WorkService


def add_transfer_records(original, trial, chat):
    root = "data/astb/artifacts"
    scope = "chat:" + chat
    source = ContentAddressedArtifactStore(str(original / root))
    source.put_bytes(b"Fixture file\n", scope=scope, kind="attachment", media_type="text/plain")
    shutil.copytree(original / root, trial / root)
    copied = ContentAddressedArtifactStore(str(trial / root))
    copied.put_bytes(b"", scope=scope, kind="attachment", media_type="text/plain")

    work = WorkService.open(str(trial / "data/work/work.sqlite3"), worker_id="comparison")
    repo = work.repository
    kind = "automation.execute.v1"
    task = {
        "id": "offline", "model_route": {"mode": "cloud", "provider": "fixture", "model": "inert"},
    }
    at = time.time() - 3600
    job = repo.create_job(
        kind=kind, owner_kind="automation", owner_id=task["id"], max_attempts=3,
        available_at=at, idempotency_key="automation:offline:manual:sample",
        input_manifest={
            "task": task, "checkpoint_scope": "job", "trigger_source": "manual",
            "claim_id": "", "claim_kind": "", "payload": "", "cancellation_epoch": 0,
        },
    )
    lease = repo.lease_next_job("comparison", kinds=[kind], now=at + 1)
    assert lease.job_id == job.job_id
    owner = dict(lease_owner=lease.lease_owner, lease_epoch=lease.lease_epoch)
    repo.start_job(job.job_id, now=at + 2, **owner)
    repo.update_job_progress(job.job_id, {"automation_finished": "skipped"}, now=at + 3, **owner)
    repo.release_job(job.job_id, now=at + 4, retry_delay_s=1, **owner)
    reserved = repo.lease_next_job("comparison", kinds=[kind], now=at + 6)
    assert reserved.job_id == job.job_id and reserved.attempt == 2
    assert not work.scheduler.running

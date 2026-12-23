"""Reading a manual automation receipt cannot resume a paused trial job."""

from contextlib import closing
import json
import sqlite3
import time

import pytest

from tests.test_rust_host import BINARY, native_session, running
from work_fabric.service import WorkService

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def _saved_work(path):
    with closing(sqlite3.connect(path)) as db:
        return [db.execute(f"SELECT * FROM {name} ORDER BY rowid").fetchall()
                for name in ("work_job", "work_event")]


def _request(ws, task, key, op="run:get"):
    ws.send(json.dumps({"type": f"automation:{op}", "id": task, "request_id": key}))
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        item = json.loads(ws.recv(timeout=max(.1, deadline - time.monotonic())))
        if item.get("request_id") == key:
            assert "private-input" not in json.dumps(item)
            return item
    pytest.fail("missing correlated automation receipt")


def test_trial_only_reads_exact_manual_automation_receipts(tmp_path):
    database = tmp_path / "data/work/work.sqlite3"
    database.parent.mkdir(parents=True)
    work = WorkService.open(str(database), worker_id="fixture")
    for key, source, owner in [("inspect", "manual", "sample"), ("clock", "schedule", "sample"),
                               ("wrong", "manual", "foreign")]:
        job = work.jobs.create(
            "automation.execute.v1", owner_kind="automation", owner_id="sample",
            idempotency_key=f"automation:sample:manual:{key}", available_at=1,
            input_manifest={"trigger_source": source, "task": {"id": owner, "prompt": "private-input"}},
        )
        if key == "inspect":
            job_id = job.job_id
    original = _saved_work(database)
    for _ in range(2):
        with running(tmp_path, mode="native-trial") as host:
            with host.ws() as ws:
                native_session(ws)
                expected = {"type": "automation:accepted", "action": "run", "id": "sample",
                            "request_id": "inspect", "job_id": job_id, "status": "queued"}
                assert _request(ws, "sample", "inspect") == expected
                for task, key in [("other", "inspect"), ("sample", "missing"),
                                  ("sample", "clock"), ("sample", "wrong")]:
                    assert _request(ws, task, key)["error"] == "automation_run_unknown"
                for key in ("inspect", "fresh"):
                    assert _request(ws, "sample", key, "run")["error"] == "trial_profile"
                assert _request(ws, "sample", "inspect") == expected
                assert not host.call("GET", "/health").json()["work"]["scheduler_running"]
            host.shutdown()
        assert _saved_work(database) == original

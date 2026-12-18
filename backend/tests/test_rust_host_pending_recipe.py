"""Exercise a dormant previous-app launch, with no engine, node, or credential configured."""

from contextlib import closing
import json
import re
import sqlite3

import pytest

from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_inference import PRIVATE, ask, save
from work_fabric.scope import WorkScope
from work_fabric.service import WorkService


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
CANCEL = "inference:recipe:cancel-queued"
FUTURE = 4_102_444_800


def pending(root, category="remote", *, automatic=False):
    legacy = category == "remote"
    recipe = {
        "id": "earlier", "name": "Previous Δ", "runtime_id": "llamacpp" if legacy else "vllm",
        "node_id": "inert" if legacy else "", "remote_recipe_id": "remote" if legacy else "",
        "autostart": automatic, "model_path": "not-a-model.gguf", "environment": {"SAMPLE": PRIVATE},
        "arguments": [PRIVATE],
    }
    path = save(root, "recipes", [recipe])
    work = WorkService.open(str(root / "data/work/work.sqlite3"))
    schema = "autostart" if automatic else "node" if legacy else "standalone"
    job = work.jobs.create(
        "inference.runtime.recipe.launch.v1", owner_kind="inference_recipe", owner_id=recipe["id"],
        scope=WorkScope(), max_attempts=1, available_at=FUTURE,
        input_manifest={"recipe": recipe, "source": "autostart" if automatic else "user",
                        "schema": f"variant1.python.recipe.{schema}.v1", "binding": "0" * 64},
    )
    return path, work, job, recipe


def review(ws, job, recipe, category="remote"):
    page = ask(ws, "inference:recipes")
    assert page["guarded_controls"] is True
    assert page["launch_job_id"] == page["process"]["launch_job_id"] == job.job_id
    assert page["launching_recipe_id"] == page["process"]["launching_recipe_id"] == recipe["id"]
    assert page["process"]["ready"] is False and page["items"][0]["status"] == "starting"
    row = page["queued_python_launch"]
    assert re.fullmatch("[a-f0-9]{64}", row["proof"])
    assert row == {
        "proof": row["proof"], "job_id": job.job_id, "recipe_id": recipe["id"],
        "status": "queued", "category": category, "name": recipe["name"], "runtime_id": recipe["runtime_id"],
    }
    return {"type": CANCEL, "request_id": "cancel", "id": recipe["id"],
            "job_id": job.job_id, "expected_proof": row["proof"]}


def refuse(ws, msg):
    ws.send(json.dumps(msg))
    response = frame(ws, "error", request_id=msg["request_id"])
    assert response == {"type": "error", "request_id": msg["request_id"], "error": "queued_recipe_unavailable"}


@pytest.mark.parametrize("category,automatic", [("remote", True), ("unsupported_runtime", False)])
def test_only_reviewed_queued_job_changes(tmp_path, category, automatic):
    path, work, job, recipe = pending(tmp_path, category, automatic=automatic)
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as other:
        native_session(ws)
        native_session(other)
        command = review(ws, job, recipe, category)
        competing = review(other, job, recipe, category)
        assert work.jobs.require(job.job_id) == job
        ws.send(json.dumps(command))
        assert frame(ws, "inference:recipe:cancelled", request_id="cancel") == {
            "type": "inference:recipe:cancelled", "request_id": "cancel", "cancelled": True,
            "job_id": job.job_id, "id": recipe["id"], "checked_proof": command["expected_proof"],
        }
        refuse(ws, command)
        refuse(other, competing)
        final = ask(ws, "inference:recipes")
        assert "queued_python_launch" not in final and not final["launch_job_id"]
        assert final["items"][0]["status"] == "stopped" and not final["process"]["ready"]
    cancelled = work.jobs.require(job.job_id)
    assert cancelled.status == "cancelled" and cancelled.revision == job.revision + 1
    assert cancelled.attempt == 0 and len(work.jobs.list()) == 1
    assert path.read_bytes() == before


def test_only_fresh_regular_main_can_cancel(tmp_path):
    _, work, job, recipe = pending(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as other:
        chat = native_session(ws)
        native_session(other)
        command = review(ws, job, recipe)
        refuse(other, command)
        with host.ws(f"&view_role=detached_chat&view_chat_id={chat}") as pinned:
            frame(pinned, "hello")
            refuse(pinned, command)
        latest = review(ws, job, recipe)
        assert latest["expected_proof"] != command["expected_proof"]
        refuse(ws, command)
        refuse(ws, latest)
        for bad in (
            {"expected_proof": None}, {"job_id": "other"}, {"id": "other"},
            {"request_id": "inference:recipes"}, {"extra": True},
            {"type": "inference:recipe:cancel"},
        ):
            selected = review(ws, job, recipe)
            refuse(ws, {**selected, **bad})
            refuse(ws, selected)
        selected = review(ws, job, recipe)
        ws.send('{"type":"chat:session:new","request_id":"switch"}')
        assert frame(ws, "chat:session")["navigation"]["effective_id"] != chat
        refuse(ws, selected)
        old = review(ws, job, recipe)
    with running(tmp_path, mode="native-trial") as host, host.ws() as ws:
        native_session(ws)
        assert "queued_python_launch" not in ask(ws, "inference:recipes")
        refuse(ws, old)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        refuse(ws, old)
    assert work.jobs.require(job.job_id) == job


def test_recipe_file_must_remain_the_exact_unique_match(tmp_path):
    path, work, job, recipe = pending(tmp_path)
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        for rows in ([], [recipe, recipe], [{**recipe, "arguments": ["changed"]}]):
            command = review(ws, job, recipe)
            save(tmp_path, "recipes", rows)
            refuse(ws, command)
            assert "queued_python_launch" not in ask(ws, "inference:recipes")
            path.write_bytes(before)
        assert work.jobs.require(job.job_id) == job


@pytest.mark.parametrize("edit", [
    "revision=revision+1", "attempt=1", "started_at=1", "lease_epoch=1",
    "continuation=1", "cancel_requested=1", "status='waiting'",
    f"status='leased',lease_owner='other',lease_expires_at={FUTURE}",
    f"status='running',attempt=1,started_at=1,lease_owner='other',lease_expires_at={FUTURE}",
    "kind='inference.runtime.recipe.launch.native.v1'",
    "input_manifest_json=json_set(input_manifest_json,'$.binding','changed')",
    "owner_id='other'", "owner_kind='other'",
])
def test_decision_rechecks_owner_identity_and_prior_attempt(tmp_path, edit):
    _, _, job, recipe = pending(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        command = review(ws, job, recipe)
        with closing(sqlite3.connect(tmp_path / "data/work/work.sqlite3")) as db:
            with db:
                db.execute(f"UPDATE work_job SET {edit} WHERE job_id=?", (job.job_id,))
            prior = db.execute("SELECT * FROM work_job").fetchall()
            refuse(ws, command)
            assert db.execute("SELECT * FROM work_job").fetchall() == prior
            if not edit.startswith(("owner_", "input_manifest")):
                assert "queued_python_launch" not in ask(ws, "inference:recipes")

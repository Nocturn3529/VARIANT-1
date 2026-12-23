"""A saved local recipe runs only in an explicitly selected, owned simulator."""

import json
import sqlite3
import time
from contextlib import closing

import pytest

from tests.test_rust_host import BINARY, finish, frame, native_session, running, submit
from tests.test_rust_host_inference import PRIVATE, ask
from tests.test_rust_host_local import assert_gone, configure, local, select, simulator
from tests.test_rust_host_recipes import edit
from work_fabric.scope import WorkScope
from work_fabric.service import WorkService

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def control(ws, action, request, expected="inference:runtime:process", **fields):
    ws.send(json.dumps({"type": f"inference:{action}", "request_id": request, **fields}))
    reply = frame(ws, expected, request_id=request)
    assert PRIVATE not in json.dumps(reply)
    return reply


def status(root, job_id):
    with closing(sqlite3.connect(root / "data/work/work.sqlite3")) as db:
        db.row_factory = sqlite3.Row
        record = db.execute("SELECT * FROM work_job WHERE job_id=?", (job_id,)).fetchone()
    assert record is not None
    assert record["kind"] == "inference.runtime.recipe.launch.native.v1"
    assert record["owner_kind"] == "inference_recipe" and not record["chat_id"]
    assert PRIVATE not in record["input_manifest_json"]
    return record


def settle(root, job_id, expected):
    deadline = time.monotonic() + 18
    while time.monotonic() < deadline:
        record = status(root, job_id)
        if record["status"] in ("succeeded", "failed", "cancelled", "unknown_effect"):
            assert record["status"] == expected, dict(record)
            assert record["attempt"] == record["max_attempts"] == 1
            return record
        time.sleep(0.04)
    pytest.fail(str(dict(record)))


def recipe(ws, model):
    result, _ = edit(ws, "recipe:save", "recipe", recipe={
        "name": "Local Δ", "model_path": model, "runtime_id": "llamacpp",
        "arguments": ["--ignored", PRIVATE], "environment": {"IGNORED": PRIVATE},
    })
    return result["recipe"]


def test_local_recipe_job_replay_restart_and_evict(tmp_path, simulator):
    directory, models, config = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        row = recipe(ws, models["second"])
        key = row["id"]
        with host.ws(f"&view_role=detached_chat&view_chat_id={chat}") as detached:
            frame(detached, "hello")
            assert control(detached, "recipe:launch", "detached", "error", id=key)["error"] == "main_deck_required"
        control(ws, "recipe:launch", "stale", "error", id=key, expected_updated_at=0)
        assert not (directory / "starts").exists()
        first = control(ws, "recipe:launch", "go", id=key)["job_id"]
        settle(tmp_path, first, "succeeded")
        page = ask(ws, "inference:recipes")
        assert page["active_recipe_id"] == key and page["items"][0]["status"] == "running"
        control(ws, "recipe:remove", "active", "error", id=key)
        process = page["process"]
        assert process["ready"] and process["pid"] and process["endpoint"].startswith("http://127.0.0.1:")
        assert json.loads(config.read_text())["local"]["model"] == models["second"]
        assert control(ws, "recipe:launch", "go", id=key)["job_id"] == first
        assert ask(ws, "inference:operations")["runtime"]["pid"] == process["pid"]
        restarted = control(ws, "runtime:restart", "again", id=key)["job_id"]
        assert restarted != first
        settle(tmp_path, restarted, "succeeded")
        assert control(ws, "runtime:restart", "again", id=key)["job_id"] == restarted
        assert ask(ws, "inference:platform:get", "inference:platform")["recipes"]["process"]["pid"] != process["pid"]
        assert ask(ws, "inference:logs", limit=1)["items"][0]["recipe_id"] == key
        control(ws, "runtime:evict", "wrong", "error", id="other")
        page = control(ws, "runtime:evict", "stop", "inference:recipes", id=key)
        assert not page["process"]["ready"] and page["active_recipe_id"] == ""
        assert_gone(directory)
    with running(tmp_path, mode="native") as fresh, fresh.ws() as ws:
        native_session(ws)
        assert not ask(ws, "inference:recipes")["process"]["ready"]
        assert control(ws, "recipe:launch", "go", id=key)["job_id"] == first
        assert len((directory / "starts").read_text().splitlines()) == 2


def test_cancel_waiting_recipe_reaps_children_and_keeps_selection(tmp_path, simulator):
    directory, models, config = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        key = recipe(ws, models["wait"])["id"]
        job = control(ws, "recipe:launch", "queued", id=key)["job_id"]
        deadline = time.monotonic() + 16
        while not any(directory.glob("*.child")):
            assert time.monotonic() < deadline, dict(status(tmp_path, job))
            time.sleep(0.03)
        assert ask(ws, "inference:recipes")["launch_job_id"] == job
        assert control(ws, "recipe:launch", "queued", id=key)["job_id"] == job
        control(ws, "recipe:remove", "busy", "error", id=key)
        control(ws, "recipe:launch", "other", "error", id=key)
        control(ws, "recipe:cancel", "wrong", "error", job_id="old-job")
        assert not status(tmp_path, job)["cancel_requested"]
        assert control(ws, "recipe:cancel", "cancel", "inference:recipe:cancelled", job_id=job)["cancelled"]
        settle(tmp_path, job, "cancelled")
        assert_gone(directory)
        assert json.loads(config.read_text())["local"]["model"] == models["first"]


def test_direct_model_switch_revokes_the_previous_recipe(tmp_path, simulator):
    directory, models, _ = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        key = recipe(ws, models["second"])["id"]
        job = control(ws, "recipe:launch", "switch", id=key)["job_id"]
        settle(tmp_path, job, "succeeded")
        select(ws, chat, models["first"], "direct", True)
        assert not ask(ws, "inference:recipes")["active_recipe_id"]
        control(ws, "runtime:evict", "old", "error", id=key)
        control(ws, "runtime:restart", "stale", "error", id=key)
    assert_gone(directory)


@pytest.mark.parametrize("candidate", ["wait", "abort"])
def test_rejected_switch_restores_prior_recipe_controls(tmp_path, simulator, candidate):
    directory, models, _ = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        original = recipe(ws, models["first"])["id"]
        other = recipe(ws, models[candidate])["id"]
        assert other != original
        job = control(ws, "recipe:launch", "first", id=original)["job_id"]
        settle(tmp_path, job, "succeeded")
        previous = ask(ws, "inference:recipes")["process"]
        previous_children = set(directory.glob("*.child"))
        job = control(ws, "recipe:launch", "replacement", id=other)["job_id"]
        if candidate == "wait":
            deadline = time.monotonic() + 16
            while not (set(directory.glob("*.child")) - previous_children):
                assert time.monotonic() < deadline, dict(status(tmp_path, job))
                time.sleep(.03)
            control(ws, "recipe:remove", "switching", "error", id=original)
            control(ws, "recipe:cancel", "cancel", "inference:recipe:cancelled", job_id=job)
            settle(tmp_path, job, "cancelled")
        else:
            settle(tmp_path, job, "failed")
        actual = local(ws, "get", "recovered")["runtime"]
        assert actual["model"] == models["first"] and actual["pid"] != previous["pid"]
        restored = ask(ws, "inference:recipes")
        assert restored["active_recipe_id"] == original
        assert restored["process"]["pid"] == actual["pid"]
        assert restored["process"]["started_at"] > previous["started_at"]
        control(ws, "runtime:evict", "stale", "error", id=other)
        control(ws, "runtime:evict", "correct", "inference:recipes", id=original)
        assert_gone(directory)


def test_failed_launch_restores_a_running_local_model_without_replaying(tmp_path, simulator):
    directory, models, config = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        submit(ws, chat, "running", "exercise the initial selection")
        assert finish(ws, chat, "running") == "local reply"
        assert local(ws, "get", "verify")["runtime"]["ready"]
        key = recipe(ws, models["abort"])["id"]
        job = control(ws, "recipe:launch", "fail", id=key)["job_id"]
        settle(tmp_path, job, "failed")
        runtime = local(ws, "get", "restored")["runtime"]
        assert runtime["model"] == models["first"] and runtime["ready"]
        assert json.loads(config.read_text())["local"]["model"] == models["first"]
        failed = ask(ws, "inference:recipes")
        assert failed["process"]["last_error"] and not failed["active_recipe_id"]
        assert control(ws, "recipe:launch", "fail", id=key)["job_id"] == job
        assert local(ws, "get", "same")["runtime"]["pid"] == runtime["pid"]
        edit(ws, "recipe:save", "recipe", recipe={"id": key, "model_path": models["second"]})
        control(ws, "recipe:launch", "fail", "error", id=key)
        assert local(ws, "get", "same2")["runtime"]["pid"] == runtime["pid"]
    assert_gone(directory)


def test_python_pending_launch_blocks_second_owner_until_precise_cancel(tmp_path, simulator):
    directory, models, _ = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        key = recipe(ws, models["second"])["id"]
    work = WorkService.open(str(tmp_path / "data/work/work.sqlite3"))
    plans = json.loads((tmp_path / "data/inference/recipes.json").read_bytes())
    queued = work.jobs.create(
        "inference.runtime.recipe.launch.v1", owner_kind="inference_recipe", owner_id=key,
        scope=WorkScope(), max_attempts=3, idempotency_key="legacy",
        input_manifest={"recipe": plans["items"][0], "source": "user"},
    )
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        listing = ask(ws, "inference:recipes")
        assert listing["launch_job_id"] == queued.job_id
        assert listing["process"]["launching_recipe_id"] == key
        control(ws, "recipe:launch", "legacy", "error", id=key)
        control(ws, "recipe:launch", "second", "error", id=key)
        control(ws, "recipe:cancel", "missing", "error")
        control(ws, "recipe:cancel", "wrong", "error", job_id="stale")
        assert work.jobs.require(queued.job_id).status == "queued"
        assert control(ws, "recipe:cancel", "stop", "inference:recipe:cancelled",
                       job_id=queued.job_id)["cancelled"]
        assert work.jobs.require(queued.job_id).status == "cancelled"
        control(ws, "recipe:launch", "legacy", "error", id=key)
        assert not (directory / "starts").exists()
        settle(tmp_path, control(ws, "recipe:launch", "new", id=key)["job_id"], "succeeded")
    assert_gone(directory)


def test_cold_owner_cannot_start_a_queued_restart(tmp_path, simulator):
    directory, models, _ = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        key = recipe(ws, models["second"])["id"]
        settle(tmp_path, control(ws, "recipe:launch", "go", id=key)["job_id"], "succeeded")
        job = control(ws, "runtime:restart", "once", id=key)["job_id"]
        original = settle(tmp_path, job, "succeeded")
        manifest = json.loads(original["input_manifest_json"])
        assert manifest["restart"] and len(manifest["expected_instance"]) == 64
    assert_gone(directory)
    count = (directory / "starts").read_bytes()
    work = WorkService.open(str(tmp_path / "data/work/work.sqlite3"))
    queued = work.jobs.create(
        original["kind"], owner_kind="inference_recipe", owner_id=key,
        scope=WorkScope(), max_attempts=1, idempotency_key="after-shutdown",
        input_manifest=manifest,
    )
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        settle(tmp_path, queued.job_id, "failed")
        assert not ask(ws, "inference:recipes")["active_recipe_id"]
        assert (directory / "starts").read_bytes() == count


def test_native_editor_never_arms_a_python_launch_on_downgrade(tmp_path, simulator):
    directory, models, _ = configure(tmp_path, simulator)
    file = tmp_path / "data/inference/recipes.json"
    file.parent.mkdir(parents=True, exist_ok=True)
    saved = {"id": "legacy", "name": "Preserve", "runtime_id": "mlx", "model": "old",
             "autostart": True, "environment": {"FIXTURE": PRIVATE}}
    file.write_text(json.dumps({"version": 1, "items": [saved]}))
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        control(ws, "recipe:save", "edit", "error", recipe={"id": "legacy", "model": "changed"})
        control(ws, "recipe:save", "arm", "error", recipe={"model_path": models["first"], "autostart": True})
        assert json.loads(file.read_bytes())["items"] == [saved]
        edit(ws, "recipe:save", "recipe", recipe={"id": "legacy", "autostart": False})
        after = json.loads(file.read_bytes())["items"][0]
        assert after.pop("created_at") > 0 and after.pop("updated_at") > 0
        assert after == {**saved, "autostart": False}
        edit(ws, "recipe:save", "recipe", recipe={"id": "legacy", "model": "changed"})
        assert not (directory / "starts").exists()


def test_queued_launch_requires_the_same_second_shard_after_reopening(tmp_path, simulator):
    directory, models, _ = configure(tmp_path, simulator)
    folder = tmp_path / "models/user"
    first = folder / "model-00001-of-00002.gguf"
    second = folder / "model-00002-of-00002.gguf"
    first.write_bytes(b"GGUFpart")
    second.write_bytes(b"GGUFsame")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        key = recipe(ws, str(first.resolve()))["id"]
        job = control(ws, "recipe:launch", "original", id=key)["job_id"]
        row = settle(tmp_path, job, "succeeded")
    assert_gone(directory)
    manifest = json.loads(row["input_manifest_json"])
    assert len(manifest["file_identity"]) == 64 and manifest["restart"] is False
    work = WorkService.open(str(tmp_path / "data/work/work.sqlite3"))
    queued = work.jobs.create(
        row["kind"], owner_kind="inference_recipe", owner_id=key, idempotency_key="reserved",
        scope=WorkScope(), input_manifest=manifest, max_attempts=1,
    )
    second.rename(tmp_path / "earlier.gguf")
    second.write_bytes(b"GGUFedit")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        settle(tmp_path, queued.job_id, "failed")
        assert not ask(ws, "inference:recipes")["active_recipe_id"]
        control(ws, "recipe:launch", "original", "error", id=key)
        assert len((directory / "starts").read_text().splitlines()) == 1
        fresh = control(ws, "recipe:launch", "explicit", id=key)
        settle(tmp_path, fresh["job_id"], "succeeded")
    assert_gone(directory)

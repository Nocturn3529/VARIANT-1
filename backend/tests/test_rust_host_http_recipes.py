"""One local simulator, shared by the authenticated HTTP and main-window controls."""

import json
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest

from tests.test_rust_host import BINARY, native_session, running
from tests.test_rust_host_http import CHAT, PROMPT, request
from tests.test_rust_host_inference import PRIVATE, ask
from tests.test_rust_host_local import assert_gone, configure, local, select, simulator
from tests.test_rust_host_recipe_launch import control, recipe, settle


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def test_launch_receipt_and_status_are_shared_with_the_main_window(tmp_path, simulator):
    directory, models, _ = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        row = recipe(ws, models["second"])
        key = row["id"]
        path = f"/launch/{key}"
        assert host.call("POST", path).status_code == 401
        assert request(host, path, {"expected_updated_at": 0}).status_code == 409
        assert not (directory / "starts").exists()
        spec = {"request_id": "same-request", "expected_updated_at": row["updated_at"]}
        result = request(host, path, spec)
        assert result.status_code == 200, result.text
        receipt = result.json()
        assert receipt["request_id"] == spec["request_id"]
        assert receipt["type"] == "inference:runtime:process"
        job = receipt["job_id"]
        settle(tmp_path, job, "succeeded")
        assert request(host, path, spec).json()["job_id"] == job
        assert control(ws, "recipe:launch", spec["request_id"], id=key)["job_id"] == job
        assert len((directory / "starts").read_text().splitlines()) == 1
        page = request(host, "/recipes").json()
        assert page["guarded_controls"] is True
        assert page["active_recipe_id"] == key and page["items"][0]["status"] == "running"
        instance = page["process"]["instance_id"]
        assert len(instance) == 64
        for route in ("/status", "/v1/status"):
            data = request(host, route).json()
            assert data["recipes"]["recipe_id"] == key
            assert data["recipes"]["instance_id"] == data["runtime"]["instance_id"] == instance
            assert PRIVATE not in json.dumps([data, page, receipt])
        control(ws, "runtime:restart", "stale", "error", id=key, expected_instance="0" * 64)
        fresh = control(ws, "runtime:restart", "fresh", id=key, expected_instance=instance)
        settle(tmp_path, fresh["job_id"], "succeeded")
        current = ask(ws, "inference:recipes")["process"]["instance_id"]
        assert current != instance
        control(ws, "runtime:evict", "late", "error", id=key, expected_instance=instance)
        assert request(host, "/evict", {"id": key, "expected_instance": instance}).status_code == 409
        assert request(host, "/evict", {"id": "wrong"}).status_code == 409
        assert request(host, "/status").json()["recipes"]["instance_id"] == current
        assert request(host, "/evict", {"id": key, "expected_instance": current}).json() == {"ok": True}
        assert not ask(ws, "inference:recipes")["active_recipe_id"]
        assert not request(host, "/recipes").json()["active_recipe_id"]
        assert_gone(directory)


def test_bodyless_launch_can_be_cancelled_by_exact_job_only(tmp_path, simulator):
    directory, models, _ = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        key = recipe(ws, models["wait"])["id"]
        path = f"/launch/{key}"
        receipt = host.call("POST", path, headers=host.auth).json()
        job = receipt["job_id"]
        assert receipt["request_id"]
        deadline = time.monotonic() + 16
        while not any(directory.glob("*.child")):
            assert time.monotonic() < deadline
            time.sleep(.03)
        page = request(host, "/recipes").json()
        assert page["launching_recipe_id"] == key and page["launch_job_id"] == job
        for route in ("/status", "/v1/status"):
            pending = request(host, route).json()["recipes"]
            assert pending["launching_recipe_id"] == key and pending["launch_job_id"] == job
        assert request(host, path, {"request_id": receipt["request_id"]}).json()["job_id"] == job
        assert request(host, path, {}).status_code == 409
        assert host.call("POST", "/evict", headers=host.auth).status_code == 409
        assert control(ws, "recipe:cancel", "cancel", "inference:recipe:cancelled", job_id=job)["cancelled"]
        settle(tmp_path, job, "cancelled")
        assert_gone(directory)


def test_control_body_cannot_override_launch_or_fall_back_to_an_unscoped_evict(tmp_path, simulator):
    directory, models, _ = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        key = recipe(ws, models["second"])["id"]
        path = f"/launch/{key}"
        for invalid in ({"arguments": ["--ignored"]}, {"environment": {}}, {"model_path": models["first"]},
                        {"request_id": ""}, {"request_id": None}, {"expected_updated_at": None}, []):
            assert request(host, path, invalid).status_code == 400
        for endpoint in (path, "/evict"):
            assert request(host, endpoint + "?id=other", {}).status_code == 400
            assert request(host, endpoint, {"oversize": "a" * 4096}).status_code == 413
        assert request(host, path + "%2fother", {}).status_code == 400
        assert host.call("POST", path, headers=host.auth, content=b'{"request_id":"a","request_id":"b"}').status_code == 400
        assert not (directory / "starts").exists()
        assert request(host, "/v1/models").is_success
        for invalid in ({"id": None}, {"expected_instance": None}, {"id": ""}, {"unknown": True}, []):
            assert request(host, "/evict", invalid).status_code == 400
        assert request(host, "/evict", {"id": key}).status_code == 409
        assert request(host, "/status").json()["ready"]
        assert host.call("POST", "/evict", headers=host.auth).json() == {"ok": True}
        assert_gone(directory)


def test_stale_inventory_and_process_cannot_replace_a_new_selection(tmp_path, simulator):
    directory, models, _ = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)

        def review():
            data = local(ws, "get", "snapshot")
            assert data["guarded_controls"] is True
            row = next(row for row in data["installed"] if row["path"] == models["second"])
            return {"model_id": row["id"], "expected_file_identity": row["file_identity"],
                    "expected_current_model": data["runtime"]["model"],
                    "expected_instance": data["runtime"].get("instance_id") or ""}

        old = review()
        path = Path(models["second"])
        path.rename(tmp_path / "original")
        path.write_bytes(b"replacement")
        new = review()
        assert old["model_id"] == new["model_id"] and old["expected_file_identity"] != new["expected_file_identity"]
        local(ws, "activate", "stale-file", ok=False, **old)
        local(ws, "activate", "incomplete", ok=False, model_id=new["model_id"], expected_instance="")
        assert not (directory / "starts").exists()
        assert request(host, "/v1/models").is_success
        local(ws, "activate", "late", ok=False, **new)
        current = review()
        assert current["expected_instance"]
        local(ws, "activate", "switch", **current)
        local(ws, "eject", "old", ok=False, expected_instance=current["expected_instance"])
        changed = review()
        assert changed["expected_current_model"] == models["second"]
        assert changed["expected_instance"] and changed["expected_instance"] != current["expected_instance"]
        local(ws, "eject", "current", expected_instance=changed["expected_instance"])
        assert_gone(directory)


def test_waiting_evict_cannot_cross_a_concurrent_model_switch(tmp_path, simulator):
    directory, models, _ = configure(tmp_path, simulator)
    (directory / "gateway.case").write_text("hold")
    with running(tmp_path, mode="native") as host, host.ws() as ws, ThreadPoolExecutor(max_workers=2) as pool:
        chat = native_session(ws)
        with host.http.stream("POST", f"http://{host.base}{CHAT}", headers=host.auth, timeout=25,
                              json={"stream": True, "messages": PROMPT}) as response:
            lines = response.iter_lines()
            assert "東京" in next(lines)
            stale = pool.submit(request, host, "/evict", {"expected_instance": "1" * 64})
            assert stale.result(timeout=4).status_code == 409
            data = local(ws, "get", "inspect")
            row = next(item for item in data["installed"] if item["path"] == models["second"])
            attempt = pool.submit(local, ws, "activate", "from-old-view", ok=False,
                                  model_id=row["id"], expected_file_identity=row["file_identity"],
                                  expected_current_model=models["first"], expected_instance="")
            attempt.result(timeout=4)
            pending = pool.submit(request, host, "/evict", {})
            time.sleep(.15)
            assert not pending.done()
            change = pool.submit(select, ws, chat, models["second"], "replacement", True)
            deadline = time.monotonic() + 6
            while not request(host, "/status").json()["runtime"]["switching"]:
                assert time.monotonic() < deadline
                time.sleep(.03)
            (directory / "resume").touch()
            assert "data: [DONE]" in list(lines)
        assert pending.result(timeout=8).status_code == 409
        change.result(timeout=12)
        status = request(host, "/status").json()
        assert status["ready"] and status["runtime"]["model"] == models["second"]
    assert_gone(directory)

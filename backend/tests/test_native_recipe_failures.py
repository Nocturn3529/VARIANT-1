import time

import httpx
import pytest

from tests.test_rust_host import BINARY, native_session, running
from tests.test_rust_host_http import request
from tests.test_rust_host_inference import ask
from tests.test_rust_host_local import assert_gone, configure, simulator
from tests.test_rust_host_recipe_launch import control, recipe, settle

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def test_failed_launch_gate_is_scoped_and_never_replays_a_job(tmp_path, simulator):
    directory, models, _ = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        key = recipe(ws, models["abort"])["id"]
        path = f"/launch/{key}"
        control(ws, "recipe:launch", "stale", "error", id=key, expected_updated_at=0)
        for number in range(1, 4):
            rid = f"bad-start-{number}"
            job = control(ws, "recipe:launch", rid, id=key)["job_id"]
            settle(tmp_path, job, "failed")
            state, = ask(ws, "inference:recipes")["items"]
            assert state["crash_loop"] == {"failures": number, "blocked": number == 3, "window_s": 300}
            assert request(host, path, {"request_id": rid}).json()["job_id"] == job
            assert len((directory / "starts").read_text().splitlines()) == number
        for page in (request(host, "/recipes").json(), ask(ws, "inference:platform:get", "inference:platform")["recipes"]):
            assert page["items"][0]["status"] == "error"
            assert page["items"][0]["crash_loop"]["blocked"] is True
        control(ws, "recipe:launch", "fourth", "error", id=key)
        assert request(host, path, {"request_id": "fifth"}).status_code == 409
        assert len((directory / "starts").read_text().splitlines()) == 3
        alternate = recipe(ws, models["second"])["id"]
        settle(tmp_path, control(ws, "recipe:launch", "other", id=alternate)["job_id"], "succeeded")
        page = control(ws, "runtime:evict", "stop", "inference:recipes", id=alternate)
        rows = {item["id"]: item for item in page["items"]}
        assert rows[alternate]["crash_loop"]["failures"] == 0
        assert rows[key]["crash_loop"]["failures"] == 3
        assert_gone(directory)


def test_unexpected_exit_is_counted_once_and_eject_not_counted(tmp_path, simulator):
    directory, models, _ = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        key = recipe(ws, models["second"])["id"]
        settle(tmp_path, control(ws, "recipe:launch", "first", id=key)["job_id"], "succeeded")
        process = ask(ws, "inference:recipes")["process"]
        pid, port, name = (directory / "starts").read_text().strip().split("\t")
        assert int(pid) == process["pid"] and name == "second.gguf"
        with httpx.Client(trust_env=False) as client:
            response = client.get(f"http://127.0.0.1:{int(port)}/exit")
            assert response.status_code == 200
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            page = ask(ws, "inference:recipes")
            if page["items"][0]["crash_loop"]["failures"]:
                break
            time.sleep(.03)
        assert not page["active_recipe_id"] and not page["process"]["ready"]
        assert page["items"][0]["crash_loop"]["failures"] == 1
        assert request(host, "/recipes").json()["items"][0]["crash_loop"]["failures"] == 1
        assert_gone(directory)
        settle(tmp_path, control(ws, "recipe:launch", "retry", id=key)["job_id"], "succeeded")
        page = control(ws, "runtime:evict", "stop", "inference:recipes", id=key)
        assert page["items"][0]["crash_loop"]["failures"] == 1
        assert_gone(directory)

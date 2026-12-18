"""Native inference operations, health and prewarm in disposable profiles."""

from datetime import datetime, timezone
from pathlib import Path
import json
import socket
from types import SimpleNamespace
import time

import pytest

from model_runtime.benchmark import InferenceBenchmark
from model_runtime import inference_observability as metrics
from model_runtime.llama_runtime_pins import LLAMA_TAG
from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_local import assert_gone, configure, local, simulator
from work_fabric.service import WorkService

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
PRIVATE = "fixture-do-not-project"
INSTALL = "inference.runtime.install.v1"


def save(profile, name, items):
    path = profile / "data/inference" / (name + ".json")
    path.parent.mkdir(exist_ok=True, parents=True)
    path.write_text(json.dumps({"version": 1, "items": items}), encoding="utf-8")
    return path


def ask(ws, topic, expected=None, **payload):
    ws.send(json.dumps({"type": topic, "request_id": topic, **payload}))
    expected = expected or topic
    result = frame(ws, expected, request_id="" if expected == "inference:telemetry" else topic)
    assert PRIVATE not in json.dumps(result)
    return result


def test_fresh_inspection_no_probes_or_mutation(tmp_path):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            session = native_session(ws)
            page = ask(ws, "inference:platform:get", "inference:platform")
            assert page["read_only"] and not page["gateway"]["enabled"]
            assert page["install_jobs"] == [] and page["local_runtime"]["installed_builds"] == []
            local = page["local_runtime"]
            target, = page["targets"]
            assert target["id"] == "managed-binary:llamacpp"
            assert target["manageable"] == local["supported"] == local["native_install"]
            if local["supported"]:
                assert local["recommended_backend"] in local["available_backends"]
                assert local["tag"] == LLAMA_TAG
            for key in ("recipes", "nodes", "benchmarks"):
                assert page[key]["items"] == []
            sample = ask(ws, "hardware:telemetry")
            assert sample["available"] and sample["ram_total_mb"] > 0
            assert sample["memory"]["available_mb"] == sample["ram_available_mb"]
            assert sample["cpu"]["utilization_pct"] is None
            assert sample["process_scope"] == "host_kernels_and_managed_model"
            assert sample["variant1_process_count"] == 1
            assert sample["variant1_processes"][0]["name"] == "Host"
            observed = ask(ws, "inference:operations")
            assert observed["hardware_available"]
            assert observed["hardware_series"][-1]["ts"] == sample["ts"]
            assert observed["resource_peaks"]["variant1_rss_mb"] == sample["variant1_rss_mb"]
            live = ask(ws, "inference:telemetry")
            assert not live["available"] and not live["engine_ready"]
            assert live["runtime_id"] == "llamacpp" and live["status"] == "idle"
            assert ask(ws, "inference:logs", limit="10")["items"] == []
            assert not ask(ws, "inference:install:jobs")["items"]
            doctor = ask(ws, "inference:doctor", runtime_id="  MLX ")
            assert doctor["runtime_id"] == "mlx" and doctor["summary"] == "warn"
            assert doctor["targets"] == page["targets"]
            assert ask(ws, "inference:doctor", "error", runtime_id=PRIVATE)["error"] == "handler_failed:inference:doctor"
            assert ask(ws, "inference:logs", "error", limit=[])["error"] == "handler_failed:inference:logs"
            for action in ("recipe:save", "node:save"):
                result = ask(ws, "inference:" + action, "error", endpoint=PRIVATE, id=PRIVATE)
                assert result["error"] == "inference_change_rejected"
            for action in ("install", "install:cancel", "recipe:start", "node:probe",
                           "runtime:stop", "benchmark:start", "benchmark:cancel"):
                result = ask(ws, "inference:" + action, "error", endpoint=PRIVATE, id=PRIVATE)
                assert result["error"] == "inference_operation_unavailable"
            with host.ws(f"&view_role=detached_chat&view_chat_id={session}") as detached:
                frame(detached, "hello")
                for topic in ("inference:operations", "inference:nodes", "hardware:telemetry",
                              "inference:telemetry", "inference:install:jobs", "inference:install"):
                    assert ask(detached, topic, "error")["error"] == "main_deck_required"
        host.shutdown()
    assert not (tmp_path / "data/inference").exists()
    assert not (tmp_path / "runtime/llamacpp").exists()


def test_saved_inventory_and_measurement_rankings(tmp_path):
    recipe = save(tmp_path, "recipes", [{
        "id": "first", "name": "α", "runtime_id": "llamacpp", "model": "a",
        "gpu_ids": [1], "endpoint": "http://127.0.0.1:1234/v1",
        "environment": {"LOCAL_KEY": PRIVATE}, "arguments": ["--auth", PRIVATE],
        "autostart": True, "launching_recipe_id": PRIVATE, "status": "running",
    }])
    node = save(tmp_path, "remote_nodes", [{
        "id": "n", "name": "Local", "base_url": "http://127.0.0.1:45678/v1",
        "management_url": f"https://user:{PRIVATE}@127.0.0.1", "api_key_env": "MY_KEY",
        "ssh_target": f"user:{PRIVATE}@127.0.0.1", "probe": {"error": PRIVATE}, "api_key": PRIVATE,
    }])
    bench = save(tmp_path, "benchmarks", [
        {"id": name, "created_at": n, "runtime_id": "llamacpp", "model": name,
         "decode_tps_avg": speed, "ttft_ms_avg": ttft, "endpoint": f"http://localhost/v1?token={PRIVATE}",
         "samples": [{"prompt": PRIVATE, "output_tokens": 15}], "hardware": {"gpu": "sim", "env": PRIVATE}}
        for n, (name, speed, ttft) in enumerate((("a", 1000, 20), ("b", 30, 30), ("c", 30, 20), ("a", 10, 40)))
    ])
    def forbidden(*args):
        pytest.fail("benchmark attempted to execute")
    expected = InferenceBenchmark(str(tmp_path), forbidden, forbidden).snapshot()
    folder = tmp_path / "runtime/llamacpp" / LLAMA_TAG / "cpu"
    folder.mkdir(parents=True)
    manifest = folder / "manifest.json"
    manifest.write_text(json.dumps({"tag": LLAMA_TAG, "backend": "cpu", "verified_version": "fixture",
                                    "binary": PRIVATE, "assets": [PRIVATE]}), encoding="utf-8")
    executable = folder / "bin/llama-server"
    executable.parent.mkdir()
    executable.write_text("this file must never be executed", encoding="utf-8")
    before = {p: p.read_bytes() for p in (recipe, node, bench, manifest, executable)}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            page = ask(ws, "inference:platform:get", "inference:platform")
            for key in ("recipes", "nodes", "benchmarks"):
                result = ask(ws, "inference:" + key)
                assert page[key]["items"] == result["items"]
            saved = page["recipes"]["items"][0]
            assert saved["status"] == "stopped" and saved["name"] == "α" and saved["gpu_ids"] == [1]
            assert not saved["arguments"] and not saved["environment"]
            assert not page["recipes"]["process"]["ready"]
            assert not page["nodes"]["items"][0]["probe"]
            assert page["nodes"]["items"][0]["api_key_env"] == "MY_KEY"
            assert page["benchmarks"]["recommendations"] == expected["recommendations"]
            assert page["benchmarks"]["items"][0]["created_at"] == 3
            assert page["benchmarks"]["items"][0]["samples"] == [{"output_tokens": 15}]
            reported = Path(page["local_runtime"]["binary"])
            assert reported.is_absolute() and reported.samefile(executable)
            assert str(reported).removeprefix("\\\\?\\") == str(executable.resolve())
            assert page["targets"][0]["installed"] and not page["targets"][0]["active"]
            assert ask(ws, "inference:doctor", runtime_id="LlamaCpp")["targets"] == page["targets"]
            assert ask(ws, "inference:operations")["benchmark_recommendations"] == expected["recommendations"]
        host.shutdown()
    assert all(path.read_bytes() == contents for path, contents in before.items())


def test_operations_match_saved_python_request_history(tmp_path, monkeypatch):
    now = time.time()
    save(tmp_path, "request_history", [
        {"request_id": str(i), "status": status, "runtime_id": "llamacpp" if i % 3 else "mlx",
         "model": f"local-{i%4}", "ttft_ms": i + 2, "latency_ms": 10 + i, "decode_tps": 100 - i,
         "finished_at": now-age, "cached_prompt_tokens": i, "processed_prompt_tokens": 3 * i,
         "output_tokens": 12, "prompt_tokens": 25, "prompt": PRIVATE, "error": PRIVATE}
        for i, (age, status) in enumerate([(87000, "complete"), (4200, "error"), (312, "cancelled")] +
                                          [(70 + i, ("complete", "error", "complete", "cancelled")[i%4]) for i in range(48)])
    ])
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            result = ask(ws, "inference:operations")
            monkeypatch.setattr(metrics, "time", SimpleNamespace(time=lambda: result["generated_at"]))
            expected = metrics.InferenceObservability(str(tmp_path)).snapshot()
            for key in ("windows", "throughput_series", "model_mix", "runtime_mix", "resource_peaks"):
                assert result[key] == expected[key], key
            assert [r["request_id"] for r in result["recent_requests"]] == [str(i) for i in range(50, 10, -1)]
            assert not result["hardware_available"] and not result["hardware_series"]
        host.shutdown()


def test_install_receipts_are_projected_without_claiming(tmp_path):
    work = WorkService.open(path=str(tmp_path / "data/work/work.sqlite3"))
    for status in ("succeeded", "unknown_effect", "queued"):
        job = work.jobs.create(INSTALL, scope={"chat_id": "installer"}, job_id=status,
                               input_manifest={"runtime_id": "llamacpp", "backend": "cpu", "token": PRIVATE})
        if status != "queued":
            lease = work.repository.lease_next_job("test", kinds=[INSTALL])
            work.repository.finish_job(job.job_id, status=status, lease_owner="test", lease_epoch=lease.lease_epoch,
                                       progress={"logs": [PRIVATE], "done_bytes": 1024, "tag": LLAMA_TAG},
                                       error=PRIVATE if status == "unknown_effect" else "")
    work.jobs.create("fixture.unrelated", job_id=PRIVATE)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            jobs = ask(ws, "inference:install:jobs")["items"]
            assert ask(ws, "inference:operations")["install_jobs"] == jobs
            assert ask(ws, "inference:platform:get", "inference:platform")["install_jobs"] == jobs
            indexed = {item["id"]: item for item in jobs}
            assert set(indexed) == {"succeeded", "unknown_effect", "queued"}
            assert indexed["succeeded"]["status"] == "done" and indexed["succeeded"]["progress"] == 100
            assert indexed["unknown_effect"]["status"] == "error" and indexed["unknown_effect"]["done_bytes"] == 1024
            assert indexed["queued"]["status"] == "queued"
            ask(ws, "inference:install:cancel", "error", job_id="queued")
        host.shutdown()
    assert work.jobs.require("queued").attempt == 0 and work.jobs.require("queued").status == "queued"


def test_usage_views_share_existing_aggregate_and_refuse_stale_data(tmp_path):
    path = tmp_path / "config/cloud_usage.json"
    day = datetime.now(timezone.utc).date().isoformat()
    stats = {"calls": 2, "prompt_tokens": 9, "completion_tokens": 3, "total_tokens": 12}
    provider = {**stats, "models": {"fixture-model": stats}, "private": PRIVATE}
    recorded = {"version": 3, "days": {day: {"providers": {"fixture": provider}}}, "limits": {}}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            empty = ask(ws, "inference:operations")
            assert not empty["cloud_usage"]["available"] and not empty["model_usage"]["available"]
            assert not path.exists()
            saved = json.dumps(recorded).encode()
            path.write_bytes(saved)
            page = ask(ws, "inference:operations")
            for kind, field in (("model:usage", "model_usage"), ("cloud:usage", "cloud_usage")):
                ws.send(json.dumps({"type": kind, "days": 30}))
                assert page[field] == frame(ws, kind)[field]
            assert page["model_usage"]["days"] == 30
            assert page["model_usage"]["totals"]["tokens"] == 12
            assert page["cloud_usage"]["providers"]["fixture"]["calls"] == 2
            assert path.read_bytes() == saved
            path.unlink()
            missing = ask(ws, "inference:operations")
            assert not missing["cloud_usage"]["available"] and not missing["model_usage"]["available"]
            assert not path.exists()
            path.write_bytes(b'{"version": 200, "days": {}}')
            stale = ask(ws, "inference:operations")
            assert not stale["cloud_usage"]["available"] and not stale["model_usage"]["available"]
            assert path.read_bytes() == b'{"version": 200, "days": {}}'
        host.shutdown()


def test_invalid_untrusted_documents_fail_closed(tmp_path):
    marker = save(tmp_path, "recipes", [{"id": PRIVATE}])
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            for contents in (b'{"version":2,"items":[]}', b'{"version":1,"items":false}', b'{"items":[',
                             b'{"version":1,"items":[],"items":[]}', b' ' * (8 * 1024 ** 2 + 1)):
                marker.write_bytes(contents)
                assert ask(ws, "inference:recipes", "error")["error"] == "handler_failed:inference:recipes"
                assert marker.read_bytes() == contents
            marker.unlink()
            other = tmp_path / "other.json"
            other.write_text(json.dumps({"version": 1, "items": [{"id": PRIVATE}]}), encoding="utf-8")
            try:
                marker.symlink_to(other)
            except OSError:
                pass
            else:
                ask(ws, "inference:platform:get", "error")
                marker.unlink()
            assert ask(ws, "inference:nodes")["items"] == []
            save(tmp_path, "recipes", [{"id": "repaired"}])
            assert ask(ws, "inference:recipes")["items"][0]["id"] == "repaired"
        host.shutdown()


def warm_profile(root, simulator, *, enabled=False, mode="cloud", selected="first", **options):
    directory, paths, config = configure(root, simulator, selected)
    settings = json.loads(config.read_bytes())
    settings.update({"mode": mode, "unrelated": {"untouched": PRIVATE}})
    settings["local"].update({"autostart": True, "prewarm": enabled, **options})
    config.write_text(json.dumps(settings), encoding="utf-8")
    return directory, paths, config


def wait_ready(ws, enabled):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        status = local(ws, "get", "status")["runtime"]
        if status["ready"] is enabled:
            return status
        time.sleep(.02)
    pytest.fail(f"local ready never became {enabled}")


def toggle(ws, enabled):
    status = ask(ws, "local:prewarm:set", "config", value=enabled)
    assert status["local_prewarm"] is enabled
    return status


def check_findings(report, heading):
    order = ("critical", "warn", "info", "ok")
    rows = report["findings"]
    assert 1 <= len(rows) <= 256
    assert report["summary"] == min((row["level"] for row in rows), key=order.index)
    for row in rows:
        assert set(row) == {"level", heading, "detail", "fix"}
        for field, size in ((heading, 256), ("detail", 512), ("fix", 512)):
            text = row[field]
            assert len(text.encode()) <= size and text.isprintable()
            assert field == "fix" or text.strip()


def test_diagnostics_omit_installed_paths_and_reject_ambiguous_projection(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        request = dict(runtime_id="", findings_only=True)
        first = ask(ws, "inference:doctor", **request)
        assert first["read_only"] and first["runtime_id"] == ""
        assert "targets" not in first and str(tmp_path) not in json.dumps(first)
        check_findings(first, "check")
        complete = ask(ws, "inference:doctor", findings_only=False)
        assert complete["targets"] and first["findings"] == complete["findings"]
        for ambiguous in (1, None, "true", []):
            error = ask(ws, "inference:doctor", "error", findings_only=ambiguous)
            assert error["error"] == "handler_failed:inference:doctor"
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
            frame(detached, "hello")
            assert ask(detached, "inference:doctor", "error", **request)["error"] == "main_deck_required"


def test_doctor_reports_static_risks_never_echoes_secrets_or_paths(tmp_path):
    path = tmp_path / "config/llm_config.json"
    path.parent.mkdir()
    settings = {
        "mode": "cloud",
        "cloud": {
            "provider": "openai", "keys": {"openai": PRIVATE, PRIVATE: "plain:" + PRIVATE},
            "credential_pools": {"anthropic": [{"id": "example", "secret": "plain:" + PRIVATE}]},
        },
    }
    saved = json.dumps(settings).encode()
    path.write_bytes(saved)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            result = ask(ws, "doctor:run", "doctor:result")
            assert result["summary"] == "critical"
            assert result["findings"][0]["level"] == "critical"
            check_findings(result, "title")
            titles = [row["title"] for row in result["findings"]]
            assert "openai key is not encrypted" in titles
            assert "anthropic key stored as plaintext (dev)" in titles
            assert "Cloud vision is active" not in titles
            assert "Images in cloud chats" in titles
            assert "Settings → Models → Accounts" in result["findings"][0]["fix"]
            assert "Settings → API keys" not in str(result)
            assert str(tmp_path) not in json.dumps(result)
            assert path.read_bytes() == saved
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
                frame(detached, "hello")
                assert ask(detached, "doctor:run", "error")["error"] == "main_deck_required"
                assert ask(detached, "local:prewarm:set", "error", value=True)["error"] == "main_deck_required"
            assert path.read_bytes() == saved
        host.shutdown()
    assert PRIVATE.encode() not in (tmp_path / "host.log").read_bytes()


def test_prewarm_false_and_disabled_doctor_inspection_are_passive(tmp_path, simulator):
    directory, _, path = warm_profile(tmp_path, simulator, mode="local")
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            assert not ask(ws, "config:get", "config")["local_prewarm"]
            for value in ("true", 1, [], None):
                assert ask(ws, "local:prewarm:set", "error", value=value)["error"] == "invalid_prewarm_request"
            assert ask(ws, "local:prewarm:set", "error", value=True, mode="local")["error"] == "invalid_prewarm_request"
            doctor = ask(ws, "doctor:run", "doctor:result")
            assert doctor["summary"] == "warn"
            assert doctor["findings"][0]["title"] == "Local engine isn't ready"
            assert "Settings → Models → Local models" in doctor["findings"][0]["fix"]
            assert "models/user" in doctor["findings"][0]["fix"]
            assert "GGUF" in doctor["findings"][0]["fix"]
            assert "first.gguf" not in json.dumps(doctor)
            assert not ask(ws, "inference:telemetry")["engine_ready"]
            assert path.read_bytes() == before
            toggle(ws, False)
            changed = json.loads(path.read_bytes())
            changed["local"]["binary"] = PRIVATE
            path.write_text(json.dumps(changed), encoding="utf-8")
            assert ask(ws, "local:prewarm:set", "error", value=True)["error"] == "local_prewarm_save_failed"
            doctor = ask(ws, "doctor:run", "doctor:result")
            assert doctor["summary"] == "warn"
            assert doctor["findings"][0]["title"] == "Health check failed to run"
            assert json.loads(path.read_bytes()) == changed
        host.shutdown()
    assert not (directory / "starts").exists()


def test_prewarm_managed_cloud_lifecycle_without_a_chat_request(tmp_path, simulator):
    directory, paths, config = warm_profile(tmp_path, simulator)
    expected = json.loads(config.read_bytes())
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as observer:
            native_session(ws)
            native_session(observer)
            assert not (directory / "starts").exists()
            toggle(ws, True)
            expected["local"]["prewarm"] = True
            assert json.loads(config.read_bytes()) == expected
            ready = wait_ready(ws, True)
            assert ready["model"] == paths["first"]
            frame(observer, "engine", local_prewarm=True, ready=True)
            toggle(ws, True)
            assert wait_ready(ws, True)["pid"] == ready["pid"]
            assert len((directory / "starts").read_text().splitlines()) == 1
            toggle(ws, False)
            wait_ready(ws, False)
            frame(observer, "engine", local_prewarm=False, ready=False)
            assert_gone(directory)
            assert not list(directory.glob("*.request"))
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            assert not ask(ws, "config:get", "config")["local_prewarm"]
            assert not ask(ws, "inference:platform:get", "inference:platform")["local_runtime"]["engine_ready"]
            ask(ws, "doctor:run", "doctor:result")
        host.shutdown()
    assert len((directory / "starts").read_text().splitlines()) == 1


def assert_local_readiness(host, expected):
    assert host.call("GET", "/health").json()["engine_ready"] is expected
    with host.ws() as observer:
        hello = frame(observer, "hello")
        config = ask(observer, "config:get", "config")
        assert hello["mode"] == config["mode"] == "local"
        assert config["local"]["ready"] is expected
        assert hello["model_ready"] is expected
        assert config["model_ready"] is expected
        assert hello["engine_ready"] is expected
        assert config["engine_ready"] is expected


def test_saved_prewarm_eject_stays_stopped_and_model_pin_survives(tmp_path, simulator):
    directory, paths, config = warm_profile(tmp_path, simulator, mode="local", enabled=True)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            ready = wait_ready(ws, True)
            assert ask(ws, "doctor:run", "doctor:result")["summary"] == "ok"
            toggle(ws, False)
            assert wait_ready(ws, True)["pid"] == ready["pid"]
            rows = local(ws, "get", "find")["installed"]
            second = next(row["id"] for row in rows if row["path"] == paths["second"])
            local(ws, "activate", "choose", model_id=second)
            assert json.loads(config.read_bytes())["local"]["model"] == paths["second"]
            toggle(ws, True)
            local(ws, "eject", "explicit-eject")
            assert_local_readiness(host, False)
            assert not ask(ws, "config:get", "config")["local"]["ready"]
            ask(ws, "doctor:run", "doctor:result")
            assert not ask(ws, "inference:telemetry")["engine_ready"]
            assert not local(ws, "get", "after")["runtime"]["ready"]
        host.shutdown()
    assert len((directory / "starts").read_text().splitlines()) == 2
    assert_gone(directory)


def test_selected_model_only_reports_ready_after_engine_admission(tmp_path, simulator):
    directory, _, _ = warm_profile(tmp_path, simulator, mode="local")
    with running(tmp_path, mode="native") as host:
        assert_local_readiness(host, False)
        assert not (directory / "starts").exists()
        with host.ws() as ws:
            native_session(ws)
            toggle(ws, True)
            wait_ready(ws, True)
            assert_local_readiness(host, True)
        host.shutdown()
    assert len((directory / "starts").read_text().splitlines()) == 1
    assert_gone(directory)


def test_borrowed_runtime_is_never_contacted_by_background_policy(tmp_path, simulator):
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen(4)
        directory, _, config = warm_profile(tmp_path, simulator, enabled=True, autostart=False,
                                            port=listener.getsockname()[1])
        with running(tmp_path, mode="native") as host:
            with host.ws() as ws:
                native_session(ws)
                assert not ask(ws, "config:get", "config")["local"]["ready"]
                ask(ws, "doctor:run", "doctor:result")
                toggle(ws, False)
                toggle(ws, True)
                ask(ws, "inference:doctor")
                assert json.loads(config.read_bytes())["local"]["autostart"] is False
            host.shutdown()
        listener.setblocking(False)
        with pytest.raises(BlockingIOError):
            listener.accept()
        assert not (directory / "starts").exists()


@pytest.mark.parametrize("missing", ["autostart", "binary", "model"])
def test_saved_prewarm_needs_an_explicit_managed_selection(tmp_path, simulator, missing):
    directory, _, config = warm_profile(tmp_path, simulator, enabled=True)
    saved = json.loads(config.read_bytes())
    del saved["local"][missing]
    config.write_text(json.dumps(saved), encoding="utf-8")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            assert not ask(ws, "config:get", "config")["local"]["ready"]
            ask(ws, "doctor:run", "doctor:result")
            toggle(ws, False)
            toggle(ws, True)
            assert not ask(ws, "config:get", "config")["local"]["ready"]
        host.shutdown()
    assert not (directory / "starts").exists()
    assert json.loads(config.read_bytes()) == saved


@pytest.mark.parametrize("cancel", ["eject", "toggle"])
def test_superseded_prewarm_cannot_restart_after_shutdown_or_eject(tmp_path, simulator, cancel):
    directory, _, _ = warm_profile(tmp_path, simulator, selected="wait")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            toggle(ws, True)
            deadline = time.monotonic() + 7
            while time.monotonic() < deadline and not list(directory.glob("*.child")):
                time.sleep(.02)
            assert list(directory.glob("*.child"))
            if cancel == "toggle":
                toggle(ws, False)
            else:
                local(ws, "eject", "cancel-warm")
            assert_gone(directory)
            assert not ask(ws, "config:get", "config")["local"]["ready"]
            assert not list(directory.glob("*.request"))
        host.shutdown()
    assert len((directory / "starts").read_text().splitlines()) == 1

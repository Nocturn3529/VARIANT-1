"""Check local model dispatch against a private llama-server simulator."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import time

import psutil
import pytest

from tests.test_rust_host import BINARY, ROOT, finish, frame, native_session, running, submit
from model_runtime.model_download import download_id, read_manifest


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


@pytest.fixture(scope="module")
def simulator(tmp_path_factory):
    compiler = os.environ.get("RUSTC") or shutil.which("rustc")
    if not compiler:
        pytest.skip("rustc required for the loopback simulator")
    exe = tmp_path_factory.mktemp("local-simulator") / ("llama-server.exe" if os.name == "nt" else "llama-server")
    subprocess.run([compiler, "--edition", "2021", str(ROOT / "rust/host/tests/model_local/server.rs"),
                    "-o", str(exe)], check=True, timeout=60)
    return exe


def configure(root, simulator, selected="first"):
    binary = root / "local bin" / simulator.name
    binary.parent.mkdir()
    shutil.copy2(simulator, binary)
    models = root / "models/user"
    models.mkdir(parents=True)
    paths = {}
    for name in ("first", "second", "abort", "wait"):
        model = models / f"{name}.gguf"
        model.write_bytes(b"fixture")
        paths[name] = str(model.resolve())
    config = root / "config/llm_config.json"
    config.parent.mkdir()
    config.write_text(json.dumps({
        "mode": "local",
        "local": {"binary": str(binary.resolve()), "model": paths[selected], "port": 0,
                  "backend": "cpu", "ctx_size": "auto"},
        "action_surface": {"support_matrix": [{
            "profile": "trusted-local.v1", "provider": "local", "model": "*.gguf",
            "adapter": "llama_cpp.chat_completions", "status": "developer",
        }]},
    }))
    return binary.parent, paths, config


def local(ws, operation, rid, *, ok=True, **args):
    ws.send(json.dumps({"type": f"local-models:{operation}", "request_id": rid, **args}))
    reply = frame(ws, "local-models:result", request_id=rid, operation=operation)
    assert reply["ok"] is ok, reply
    return reply.get("result")


def select(ws, chat, model, request, accepted, **args):
    ws.send(json.dumps({"type": "mode:set", "id": chat, "scope": "session", "mode": "local",
                        "provider": "local", "model": model, "request_id": request, **args}))
    reply = frame(ws, "session:settings:ack", request_id=request, session_id=chat)
    assert reply["status"] == ("applied" if accepted else "rejected"), reply
    if accepted:
        assert reply["route"]["model"] == model


def assert_gone(directory):
    pids = [int(line.split("\t")[0]) for line in (directory / "starts").read_text().splitlines()]
    pids.extend(int(file.read_text()) for file in directory.glob("*.child"))
    assert len(pids) >= 2
    limit = time.monotonic() + 5
    while time.monotonic() < limit and any(psutil.pid_exists(pid) for pid in pids):
        time.sleep(.05)
    assert not [pid for pid in pids if psutil.pid_exists(pid)]


def test_local_model_admission_and_persistence(tmp_path, simulator):
    directory, paths, config = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        state = local(ws, "get", "initial")
        ids = {row["path"]: row["id"] for row in state["installed"]}
        assert paths["first"] in ids
        ws.send('{"type":"model:list","request_id":"scan"}')
        assert frame(ws, "models", request_id="scan")["current"] == paths["first"]
        select(ws, "missing", paths["second"], "absent", False)
        select(ws, sid, paths["second"], "wrong", False, mmproj=str(tmp_path / "other"))
        select(ws, sid, paths["second"], "spoofed", False, session_id="missing")
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
            assert native_session(detached) == sid
            select(detached, sid, paths["second"], "detached", False)
            local(detached, "activate", "foreign", ok=False, model_id=ids[paths["second"]])
        assert not (directory / "starts").exists()
        submit(ws, sid, "one", "original")
        assert finish(ws, sid, "one") == "local reply"
        first = local(ws, "get", "server")["runtime"]
        assert first["ready"] and first["model"] == paths["first"]
        assert "original" in (directory / f"{first['pid']}.request").read_text()
        ws.send('{"type":"chat:session:new","request_id":"new"}')
        other = frame(ws, "chat:session")["navigation"]["effective_id"]
        select(ws, other, paths["second"], "changed", True)
        assert json.loads(config.read_text())["local"]["model"] == paths["second"]
        for chat, name in [(sid, "first"), (other, "second")]:
            ws.send(json.dumps({"type": "model:options", "id": chat, "request_id": name}))
            assert frame(ws, "model:options", request_id=name)["current"]["model"] == paths[name]
        local(ws, "activate", "bad", ok=False, model_id=ids[paths["abort"]])
        assert json.loads(config.read_text())["local"]["model"] == paths["second"]
        submit(ws, other, "two", "selected")
        assert finish(ws, other, "two") == "local reply"
        assert local(ws, "eject", "stop")["status"] == "ejected"
        assert not local(ws, "get", "after")["runtime"]["ready"]
        assert_gone(directory)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == other
        submit(ws, other, "three", "restarted")
        assert finish(ws, other, "three") == "local reply"
        assert local(ws, "get", "verify")["runtime"]["model"] == paths["second"]
    assert_gone(directory)


def test_owned_download_history_recovery_and_guarded_deletion(tmp_path, simulator):
    directory, paths, config = configure(tmp_path, simulator)
    repo, revision, files = "test/owned", "1" * 40, ["Δ/model.gguf", "projector/mmproj.gguf"]
    identity = download_id(repo, revision, files)
    install = tmp_path / "models/user/huggingface" / identity
    for name in files:
        target = install / name
        target.parent.mkdir(parents=True)
        target.write_bytes(b"GGUFtest")
    manifest = {"repo": repo, "revision": revision, "paths": files, "projector": files[-1]}
    (install / "variant1-download.json").write_text(json.dumps(manifest))
    history = tmp_path / "models/download-jobs.json"
    previous = dict(manifest, target=identity, id="download_" + "a" * 32, status="running",
                    phase="publishing", request_id="previous", requested_revision="main", total_bytes=16)
    interrupted = dict(previous, target="f" * 24, id="download_" + "b" * 32, request_id="other")
    history.write_text(json.dumps({"revision": 5, "jobs": [previous, interrupted]}))
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        state = local(ws, "get", "all")
        assert [job["status"] for job in state["jobs"]] == ["done", "interrupted"]
        assert state["revision"] == 6 and state["jobs"][0]["done_bytes"] == 16
        assert {"search", "files", "download", "cancel", "delete"} <= set(state["supported_actions"])
        record, = (row for row in state["installed"] if row["managed_download"])
        assert record["source"] == read_manifest(install, identity)
        projector = Path(record["mmproj"])
        assert projector == (install / files[-1]).resolve(strict=True)
        assert projector.samefile(install / files[-1])
        original = next(row for row in state["installed"] if row["path"] == paths["first"])
        local(ws, "delete", "manual", model_id=original["id"], ok=False)
        local(ws, "files", "unsafe", repo="../unsafe", ok=False)
        local(ws, "download", "unsafe-path", repo=repo, paths=["../file.gguf"], ok=False)
        assert local(ws, "cancel", "missing", job_id="inactive") == {"cancelled": False}
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
            assert native_session(detached) == sid
            local(detached, "delete", "detached", model_id=record["id"], ok=False)
        assert not (directory / "starts").exists()
        local(ws, "activate", "choose", model_id=record["id"])
        local(ws, "delete", "busy", model_id=record["id"], ok=False)
        local(ws, "eject", "stop")
        other = install / "unrelated"
        other.write_text("user file")
        local(ws, "delete", "extra", model_id=record["id"], ok=False)
        assert other.read_text() == "user file" and read_manifest(install, identity) == manifest
        other.unlink()
        assert local(ws, "delete", "confirmed", model_id=record["id"]) == {"deleted": record["id"]}
        assert not install.exists()
        local_settings = json.loads(config.read_text())["local"]
        assert (local_settings["model"], local_settings["mmproj"]) == ("", "")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        state = local(ws, "get", "restored")
        assert all(not row["managed_download"] for row in state["installed"])
        assert [job["status"] for job in state["jobs"]] == ["done", "interrupted"]
        assert len(state["installed"]) == 4


def test_cancelling_local_model_start_stops_the_loading_process(tmp_path, simulator):
    directory, _, _ = configure(tmp_path, simulator, selected="wait")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "loading", "wait")
        turn = frame(ws, "start", session_id=sid)
        # The host allows ten seconds for the separate --help probe before
        # starting the model server. Cancel only after its child is live.
        deadline = time.monotonic() + 10 + 6
        while time.monotonic() < deadline:
            children = list(directory.glob("*.child"))
            if children:
                assert len(children) == 1
                server = int(children[0].stem)
                child = children[0].read_text()
                if child.isdecimal() and any(p.pid == int(child) for p in psutil.Process(server).children()):
                    break
            try:
                event = json.loads(ws.recv(timeout=.05))
            except TimeoutError:
                continue
            assert event["type"] not in {"done", "run:settled", "error"}, event["type"]
        else:
            pytest.fail("local simulator did not confirm a live child after the launch probe")
        ws.send(json.dumps({"type": "cancel", "session_id": sid,
                            "run_id": turn["run_id"], "admission_id": turn["admission_id"]}))
        frame(ws, "cancelling", accepted=True)
        frame(ws, "done", status="cancelled", durable=True)
        frame(ws, "run:settled", run_id=turn["run_id"])
        assert_gone(directory)
        assert not list(directory.glob("*.request"))

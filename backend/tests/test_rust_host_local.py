"""Check local model dispatch against a private llama-server simulator."""

import json
import os
import shutil
import subprocess
import time

import psutil
import pytest

from tests.test_rust_host import BINARY, ROOT, finish, frame, native_session, running, submit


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

"""A model picker must not evict a local server before its history is safe."""

import json
import shutil
import time
from pathlib import Path

import pytest

from tests.support.conversation_sessions import open_sessions
from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit
from tests.test_rust_host_local import assert_gone, configure, local, simulator
from tests.test_rust_host_model_switch import chats, events, seed, unchanged
from tests.test_rust_host_usage import wire

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def pick(ws, sid, path):
    ws.send(json.dumps({"type": "mode:set", "scope": "session", "id": sid, "request_id": "smaller",
                        "mode": "local", "provider": "local", "model": str(path)}))


def result(ws, sid):
    return frame(ws, "session:settings:ack", request_id="smaller", session_id=sid)


def test_impossible_switch_keeps_live_model_and_does_not_summarize(tmp_path, simulator):
    directory, paths, config = configure(tmp_path, simulator)
    original = config.read_bytes()
    sessions = open_sessions(tmp_path / "data/conversations")
    sid = sessions.create_session()
    assert sessions.set_model_route(sid, {"mode": "local", "provider": "local", "model": paths["first"]})
    for i in range(10):
        sessions.append_messages(sid, [
            {"role": "user", "text": f"Preserve {i}. " * 240},
            {"role": "assistant", "text": f"Answer {i}."},
        ])
    before = sessions.canonical_context(sid)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        ws.send('{"type":"chat:session:new","request_id":"other"}')
        other = frame(ws, "chat:session")["navigation"]["effective_id"]
        submit(ws, other, "warmup", "warm up")
        assert finish(ws, other, "warmup") == "local reply"
        first = local(ws, "get", "live")["runtime"]
        assert first["ready"] and first["model"] == paths["first"]
        sent = directory / f"{first['pid']}.request"
        request = sent.read_bytes()
        launches = (directory / "starts").read_bytes()
        pick(ws, sid, paths["second"])
        ack = result(ws, sid)
        assert ack["status"] == "rejected" and ack["code"] == "context_compaction_failed"
        assert local(ws, "get", "still-live")["runtime"]["pid"] == first["pid"]
        assert (directory / "starts").read_bytes() == launches
        assert sent.read_bytes() == request and config.read_bytes() == original
        local(ws, "eject", "finish")
        assert_gone(directory)
        host.shutdown()
    assert sessions.get_model_route(sid)["model"] == paths["first"]
    assert sessions.canonical_context(sid) == before and not sessions.get_context_projection(sid)


@pytest.mark.parametrize("outcome", ["ready", "replaced", "bad-summary", "launch-failed"])
def test_local_activation_waits_for_verified_history_and_exact_files(
        tmp_path, simulator, provider, wire, chats, outcome):
    sid, before = seed(chats)
    directory = tmp_path / "bin"
    directory.mkdir()
    binary = directory / simulator.name
    shutil.copy2(simulator, binary)
    root = tmp_path / "models/user"
    root.mkdir(parents=True)
    initial = root / "first.gguf"
    target = root / ("abort.gguf" if outcome == "launch-failed" else "second.gguf")
    for model in (initial, target):
        model.write_bytes(b"fixture")
    path = tmp_path / "config/llm_config.json"
    cfg = json.loads(path.read_bytes())
    cfg["local"] = {"binary": str(binary), "model": str(initial), "port": 0,
                    "backend": "cpu", "ctx_size": "auto", "prewarm": False}
    cfg["action_surface"]["support_matrix"].append({
        "profile": "trusted-local.v1", "provider": "local", "model": "*.gguf",
        "adapter": "llama_cpp.chat_completions", "status": "developer",
    })
    path.write_text(json.dumps(cfg))
    original = path.read_bytes()

    def held():
        wire.partial.set()
        assert wire.resume.wait(10)
        yield from (events("truncated") if outcome == "bad-summary" else events())

    wire.events = held()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        pick(ws, sid, target)
        try:
            assert wire.partial.wait(5)
            assert not (directory / "starts").exists() and path.read_bytes() == original
            ws.send(json.dumps({"type": "session:settings:get", "id": sid, "request_id": "initial"}))
            status = frame(ws, "session:settings:snapshot", session_id=sid, request_id="initial")
            assert status["pending"] is True and status["route"]["model"] == "test-B"
            if outcome == "replaced":
                target.write_bytes(b"different model bytes")
        finally:
            wire.resume.set()
        ack = result(ws, sid)
        assert len(wire.requests) == 1 and not provider.calls
        if outcome == "ready":
            assert ack["status"] == "applied" and ack["route"]["model"] == str(target), ack
            assert ack["context_compacted"] is True
            active = local(ws, "get", "resolved")["runtime"]
            assert active["model"] == str(target) and active["ready"]
            assert json.loads(path.read_bytes())["local"]["model"] == str(target)
            local(ws, "eject", "finish")
            assert_gone(directory)
        else:
            assert ack["status"] == "rejected"
            assert path.read_bytes() == original
            assert (directory / "starts").exists() is (outcome == "launch-failed")
        host.shutdown()
    assert chats.canonical_context(sid) == before
    if outcome == "ready":
        saved = chats.get_context_projection(sid)
        assert saved["context_limit_tokens"] == active["effective_context"] == 9216
        assert saved["coverage"] == before["cursor"]
    else:
        unchanged(chats, sid, before)

@pytest.mark.parametrize("target", ["tiny", "wait"])
def test_live_limit_or_cancel_restores_previous_model_before_publishing(tmp_path, simulator, target):
    directory, paths, config = configure(tmp_path, simulator)
    original = config.read_bytes()
    wanted = Path(paths["first"]).with_name(f"{target}.gguf")
    if target == "tiny":
        wanted.write_bytes(b"fixture")
    sessions = open_sessions(tmp_path / "data/conversations")
    sid = sessions.create_session()
    assert sessions.set_model_route(sid, {"mode": "local", "provider": "local", "model": paths["first"]})
    sessions.append_messages(sid, [
        {"role": "user", "text": "Preserve this short message. " * 135},
        {"role": "assistant", "text": "Acknowledged."},
    ])
    with running(tmp_path, mode="native") as host, host.ws() as observer:
        assert native_session(observer) == sid
        submit(observer, sid, "warm-first", "Ready?")
        assert finish(observer, sid, "warm-first") == "local reply"
        first = local(observer, "get", "initial")["runtime"]
        assert first["ready"] and first["model"] == paths["first"]
        starts = directory / "starts"
        with host.ws() as owner:
            assert native_session(owner) == sid
            pick(owner, sid, wanted)
            if target == "tiny":
                ack = result(owner, sid)
                assert ack["status"] == "rejected" and ack["code"] == "context_compaction_failed"
            else:
                deadline = time.monotonic() + 16
                while time.monotonic() < deadline:
                    launch = starts.read_text().splitlines()[-1].split("\t")
                    if len(launch) == 3 and launch[2] == wanted.name:
                        child = directory / f"{launch[0]}.child"
                        if child.is_file() and child.read_text().isdecimal():
                            break
                    time.sleep(.01)
                else:
                    pytest.fail("The loading simulator did not record its child before disconnect")
        deadline = time.monotonic() + 7
        while time.monotonic() < deadline:
            current = local(observer, "get", "after")["runtime"]
            if current["ready"] and current["model"] == paths["first"] and current["pid"] != first["pid"]:
                break
            time.sleep(.03)
        else:
            pytest.fail("Original server was not restored after the selection failed")
        assert [line.split("\t")[-1] for line in starts.read_text().splitlines()] == [
            "first.gguf", wanted.name, "first.gguf"]
        assert config.read_bytes() == original
        submit(observer, sid, "restored", "Still ready?")
        assert finish(observer, sid, "restored") == "local reply"
        local(observer, "eject", "finish")
        assert_gone(directory)
        host.shutdown()
    assert sessions.get_model_route(sid)["model"] == paths["first"]

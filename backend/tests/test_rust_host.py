"""Exercise the selected development host against a private, disposable profile."""

from __future__ import annotations

from contextlib import contextmanager
import json
import os
from pathlib import Path
import secrets
import shutil
import signal
import subprocess
import sys
import time

import httpx
import psutil
import pytest
from websockets.exceptions import InvalidHandshake
from websockets.sync.client import connect


ROOT = Path(__file__).resolve().parents[2]
BINARY = os.environ.get("VARIANT1_RUST_HOST")
pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def environment(profile, owner):
    config = profile / "config"
    config.mkdir(exist_ok=True)
    settings = config / "llm_config.json"
    if not settings.exists():
        shutil.copyfile(ROOT / "config/llm_config.default.json", settings)
    keep = ("PATH", "SystemRoot", "SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT", "LANG", "LC_ALL", "TMP", "TEMP", "TMPDIR")
    return {
        **{key: os.environ[key] for key in keep if key in os.environ},
        "HOME": str(profile), "USERPROFILE": str(profile),
        "APPDATA": str(profile), "LOCALAPPDATA": str(profile),
        "VARIANT1_DATA_DIR": str(profile), "VARIANT1_CONFIG": str(config),
        "VARIANT1_LLM_CONFIG": str(settings), "VARIANT1_SECRETSTORE_KEY": str(profile / "sk"),
        "VARIANT1_UI_PID": str(owner), "VARIANT1_BACKEND_INSTANCE_ID": secrets.token_hex(12),
        "NO_PROXY": "127.0.0.1", "no_proxy": "127.0.0.1",
    }


class Host:
    def __init__(self, profile, owner, mode):
        self.profile = profile
        self.record = profile / "backend.json"
        self.log = profile / "host.log"
        self.cmd = [BINARY, "--app-root", str(ROOT), "--port-file", str(self.record), "--port", "0"]
        self.env = environment(profile, owner)
        if mode:
            self.env["VARIANT1_RUST_HOST_MODE"] = mode
        self.http = httpx.Client(trust_env=False, timeout=4)
        with self.log.open("ab") as output:
            self.proc = subprocess.Popen(
                self.cmd, cwd=profile, env=self.env, stdout=output, stderr=subprocess.STDOUT,
            )

    def ready(self):
        deadline = time.monotonic() + 45
        while time.monotonic() < deadline and self.proc.poll() is None:
            if self.record.is_file():
                self.info = json.loads(self.record.read_bytes())
                self.base = f"127.0.0.1:{self.info['port']}"
                self.auth = {"Authorization": "Bearer " + self.info["token"]}
                try:
                    response = self.call("GET", "/health")
                    if response.status_code == 200 and response.json()["ready"]:
                        return response.json()
                except httpx.TransportError:
                    pass
            time.sleep(.05)
        pytest.fail(self.log.read_text(errors="replace")[-1800:])

    def call(self, method, path, **kw):
        return self.http.request(method, "http://" + self.base + path, **kw)

    def ws(self, query=""):
        return connect(
            f"ws://{self.base}/ws?token={self.info['token']}{query}",
            open_timeout=4, close_timeout=1, compression=None, max_size=16 * 1024 * 1024,
        )

    def shutdown(self):
        assert self.call("POST", "/shutdown", headers=self.auth).status_code == 202
        assert self.proc.wait(timeout=12) == 0, self.log.read_text(errors="replace")[-1800:]

    def close(self):
        self.http.close()
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)


@contextmanager
def running(profile, owner=None, mode=None):
    assert Path(BINARY).is_absolute()
    host = Host(profile, owner or os.getpid(), mode)
    try:
        health = host.ready()
        assert health["host_runtime"] == host.info["host_runtime"] == "rust"
        assert health["status"] == "ok" and health["version"] == host.info["version"]
        assert host.info["pid"] == host.proc.pid
        assert host.info["ui_pid"] == (owner or os.getpid())
        assert health["instance_id"] == host.info["instance_id"] == host.env["VARIANT1_BACKEND_INSTANCE_ID"]
        assert host.info["token"] not in json.dumps(health)
        if os.name != "nt":
            assert not host.record.stat().st_mode & 0o077
        yield host
    finally:
        host.close()


def frame(sock, kind, **match):
    received = []
    deadline = time.monotonic() + 12
    while time.monotonic() < deadline:
        message = json.loads(sock.recv(timeout=max(.1, deadline - time.monotonic())))
        if message["type"] == kind and all(message.get(k) == v for k, v in match.items()):
            return message
        received.append(message["type"])
    pytest.fail(f"missing {kind} in {received}")


def adapter_child(process):
    args = process.cmdline()
    return len(args) >= 2 and args[-1] == "--host-adapter" and Path(args[-2]).resolve() == ROOT / "backend/server.py"


def test_invalid_adapter_bootstrap_never_installs_a_server(tmp_path):
    result = subprocess.run(
        [sys.executable, str(ROOT / "backend/server.py"), "--host-adapter"],
        input=b'{"host_pid":1}\n', timeout=5, capture_output=True, cwd=tmp_path,
        env=environment(tmp_path, os.getpid()),
    )
    assert result.returncode and b"Invalid native host bootstrap" in result.stderr
    assert not result.stdout and not (tmp_path / "data").exists()


def test_host_auth_identity_and_serial_dispatch(tmp_path):
    with running(tmp_path) as host:
        command = [BINARY, "--check-backend-owner", str(host.proc.pid),
                   str(host.info["process_started_at"]), host.info["instance_id"], str(host.record)]
        result = subprocess.run(command, check=True, capture_output=True, timeout=5)
        assert json.loads(result.stdout) == {"ui_pid": os.getpid(), "ui_alive": True}
        command[-2] += "bad"
        assert subprocess.run(command, capture_output=True, timeout=5).returncode != 0
        assert host.call("POST", "/shutdown").status_code == 401
        assert host.call("GET", "/status").status_code == 401
        assert host.call("POST", "/_runtime/session", headers=host.auth).status_code == 404
        assert host.call("POST", "/peers/bridge", headers=host.auth).status_code == 401
        assert host.call("GET", "/v1/status", headers=host.auth).status_code == 200
        assert host.call("POST", "/tokenize", content="bad-json", headers=host.auth).status_code == 400
        for query in ("&token=other", "&view_role=invalid", "&view_role=detached_chat",
                      "&view_role=detached_chat&view_chat_id=missing"):
            with pytest.raises(InvalidHandshake):
                host.ws(query)
        with host.ws() as ws:
            assert frame(ws, "hello")["ready"]
            for msg in ({"type": "ping"}, {"type": "chat:sessions"},
                        {"type": "chat:search", "query": "needle 日本語"},
                        {"type": "chat:history:around", "session_id": "absent", "request_id": "win", "node_id": "n"}):
                ws.send(json.dumps(msg))
            frame(ws, "pong")
            chat = frame(ws, "chat:sessions")["active_id"]
            assert chat
            assert frame(ws, "chat:search:results", query="needle 日本語")["items"] == []
            assert frame(ws, "chat:history:window", request_id="win")["error"] == "history_node_unavailable"
        with host.ws(f"&view_role=detached_chat&view_chat_id={chat}") as detached:
            frame(detached, "hello")
            detached.send(json.dumps({"type": "chat:session:get", "id": "someone-else"}))
            frame(detached, "error", error="detached_chat_owner_mismatch")
        with host.ws() as new:
            frame(new, "hello")
            new.send('{"type":"ping"}')
            frame(new, "pong")
            children = psutil.Process(host.proc.pid).children()
            assert len([child for child in children if adapter_child(child)]) == 1
            host.shutdown()
        assert not host.record.exists()
        assert all(not child.is_running() for child in children)
        assert host.info["token"] not in host.log.read_text(errors="replace")


def test_same_port_file_never_starts_another_runtime_or_deletes_replacement(tmp_path):
    with running(tmp_path) as host:
        before = host.record.read_bytes()
        other = subprocess.run(host.cmd, env=host.env, cwd=tmp_path, capture_output=True, timeout=6)
        assert other.returncode and b"existing backend" in other.stderr
        assert b"runtime:startup" not in other.stderr
        assert host.record.read_bytes() == before
        replaced = tmp_path / "replacement"
        replaced.write_text('{"pid":2}')
        replaced.replace(host.record)
        host.shutdown()
        assert host.record.read_text() == '{"pid":2}'


@pytest.mark.parametrize("cause", ["ui", "adapter", pytest.param("signal", marks=pytest.mark.skipif(os.name=="nt", reason="POSIX signal"))])
def test_host_lifetime(tmp_path, cause):
    ui = subprocess.Popen([sys.executable, "-I", "-c", "import time;time.sleep(90)"])
    try:
        with running(tmp_path, owner=ui.pid) as host:
            adapter, = [p for p in psutil.Process(host.proc.pid).children()
                        if adapter_child(p)]
            if cause == "ui":
                ui.terminate()
                ui.wait(timeout=5)
            elif cause == "signal":
                host.proc.send_signal(signal.SIGTERM)
            else:
                adapter.kill()
            assert (host.proc.wait(timeout=12) == 0) == (cause != "adapter")
            assert not adapter.is_running() and not host.record.exists()
    finally:
        if ui.poll() is None:
            ui.terminate()
        ui.wait(timeout=5)


@pytest.fixture
def provider(tmp_path):
    from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
    from threading import Event, Thread
    from types import SimpleNamespace

    state = SimpleNamespace(calls=[], hold=Event(), release=Event(), tool=None)

    class Provider(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            if self.path != "/v1/chat/completions":
                return self.send_error(404)
            payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            state.calls.append(payload)
            user = next(row["content"] for row in reversed(payload["messages"]) if row["role"] == "user")
            if user == "hold":
                state.hold.set()
                state.release.wait(12)
            text = "Answer from " + payload["model"]
            delta = {"role": "assistant", "content": text}
            reason = "stop"
            if state.tool is not None and payload["messages"][-1]["role"] == "user":
                delta = {"role": "assistant", "tool_calls": [{"index": 0, "type": "function",
                         "id": "test-call", "function": {"name": "ipython", "arguments": json.dumps(state.tool)}}]}
                reason = "tool_calls"
            events = [
                {"choices": [{"index": 0, "delta": delta, "finish_reason": None}]},
                {"choices": [{"index": 0, "delta": {}, "finish_reason": reason}]},
                {"choices": [], "usage": {"prompt_tokens": 314, "completion_tokens": 8}},
            ]
            block = "".join(f"data: {json.dumps(value)}\n\n" for value in events) + "data: [DONE]\n\n"
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            try:
                self.wfile.write(block.encode())
            except OSError:
                pass

    local = ThreadingHTTPServer(("127.0.0.1", 0), Provider)
    thread = Thread(target=local.serve_forever, kwargs={"poll_interval": .05}, daemon=True)
    thread.start()
    config = tmp_path / "config"
    config.mkdir()
    document = json.loads((ROOT / "config/llm_config.default.json").read_bytes())
    document["mode"] = "cloud"
    document["cloud"].update(provider="custom-fixture", model="test-A", custom_endpoints=[{
        "id": "custom-fixture", "name": "Fixture", "model": "test-A", "models": ["test-A", "test-B"],
        "base_url": f"http://127.0.0.1:{local.server_port}/v1", "context_length": 32768,
        "discover_models": False,
    }])
    document["action_surface"]["support_matrix"].append({
        "profile": "trusted-local.v1", "provider": "custom-fixture", "adapter": "openai.*",
        "model": "test-*", "status": "developer",
    })
    (config / "llm_config.json").write_text(json.dumps(document))
    try:
        yield state
    finally:
        state.release.set()
        local.shutdown()
        local.server_close()
        thread.join(2)


def submit(ws, sid, ticket, text):
    ws.send(json.dumps({"type": "chat", "ticket_id": ticket, "request_id": ticket,
                        "client_id": "client", "session_id": sid, "text": text}))


def native_session(ws):
    frame(ws, "hello", service_runtime="native")
    ws.send('{"type":"chat:sessions"}')
    sid = frame(ws, "chat:sessions")["active_id"]
    ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
    assert frame(ws, "chat:session")["session"]["id"] == sid
    return sid


def finish(ws, sid, ticket):
    start = frame(ws, "start", session_id=sid, ticket_id=ticket)
    token = frame(ws, "token", run_id=start["run_id"])
    reply = frame(ws, "done", run_id=start["run_id"], durable=True, status="ok")
    assert token["token"] == reply["text"]
    frame(ws, "run:settled", run_id=start["run_id"])
    return reply["text"]


def test_native_host_no_adapter_and_durable_isolation(tmp_path, provider):
    with running(tmp_path, mode="native") as host:
        assert not psutil.Process(host.proc.pid).children()
        with host.ws() as ws:
            first = native_session(ws)
            ws.send(json.dumps({"type": "model:options", "id": first, "request_id": "choices"}))
            choices = frame(ws, "model:options", session_id=first, request_id="choices")
            assert choices["current"]["model"] == "test-A"
            assert [row["id"] for row in choices["providers"][0]["models"]] == ["test-A", "test-B"]
            assert not provider.calls
            submit(ws, first, "one", "first prompt Ω")
            assert finish(ws, first, "one") == "Answer from test-A"
            ws.send(json.dumps({"type": "chat:context", "id": first, "request_id": "tokens"}))
            context = frame(ws, "chat:context", session_id=first, request_id="tokens")
            assert (context["used_tokens"], context["context_limit_tokens"]) == (314, 32768)
            ws.send('{"type":"chat:session:new","request_id":"new"}')
            second = frame(ws, "chat:session")["navigation"]["effective_id"]
            assert second != first
            for model, status in [("unknown", "rejected"), ("test-B", "applied")]:
                ws.send(json.dumps({"type": "mode:set", "id": second, "scope": "session",
                                    "provider": "custom-fixture", "mode": "cloud", "model": model, "request_id": model}))
                frame(ws, "session:settings:ack", request_id=model, status=status, session_id=second)
            submit(ws, second, "two", "second prompt")
            assert finish(ws, second, "two") == "Answer from test-B"
        with host.ws(f"&view_role=detached_chat&view_chat_id={second}") as detached:
            assert native_session(detached) == second
            submit(detached, first, "wrong", "blocked")
            frame(detached, "error", error="detached_chat_owner_mismatch")
        assert not psutil.Process(host.proc.pid).children()
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            frame(ws, "hello")
            ws.send(json.dumps({"type": "chat:session:get", "id": second}))
            session = frame(ws, "chat:session")["session"]
            assert session["model_route"]["model"] == "test-B"
            assert [m["text"] for m in session["messages"]] == ["second prompt", "Answer from test-B"]
            submit(ws, second, "two", "no replay")
            frame(ws, "chat:rejected", ticket_id="two")
            submit(ws, first, "three", "remember?")
            assert finish(ws, first, "three") == "Answer from test-A"
            assert [x["model"] for x in provider.calls] == ["test-A", "test-B", "test-A"]
            assert [m["content"] for m in provider.calls[-1]["messages"] if m["role"] != "system"] == [
                "first prompt Ω", "Answer from test-A", "remember?",
            ]
            ws.send('{"type":"chat:search","query":"second prompt"}')
            assert frame(ws, "chat:search:results")["items"]
        host.shutdown()
        assert "[op] level=info source=run event=run:settled" in host.log.read_text()


def test_native_cancel_fences_and_releases_only_matching_turn(tmp_path, provider):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as other:
            sid = native_session(ws)
            frame(other, "hello")
            submit(ws, sid, "waiting", "hold")
            turn = frame(ws, "start", session_id=sid)
            assert provider.hold.wait(4)
            submit(other, sid, "busy", "duplicate")
            frame(other, "chat:rejected", session_id=sid)
            for admission, accepted in [("wrong", False), (turn["admission_id"], True)]:
                other.send(json.dumps({"type": "cancel", "session_id": sid,
                                       "run_id": turn["run_id"], "admission_id": admission}))
                frame(other, "cancelling", accepted=accepted)
            frame(ws, "done", status="cancelled", durable=True)
            frame(ws, "run:settled", session_id=sid)
            provider.release.set()
            submit(ws, sid, "next", "proceed")
            finish(ws, sid, "next")
            assert len(provider.calls) == 2
        host.shutdown()


def worker_reply(provider):
    request = provider.calls[-1]
    assert request["messages"][-2]["tool_calls"][0]["id"] == "test-call"
    reply = request["messages"][-1]
    assert reply["role"] == "tool" and reply["tool_call_id"] == "test-call"
    return json.loads(reply["content"])


def test_native_agent_loop_persists_cpython_and_fences_duplicate_effects(tmp_path, provider):
    marker = tmp_path / "effect"
    provider.tool = {"code": """
import os, sys
values = globals().get('values', []) + [42]
with open('effect', 'a') as f:
    _ = f.write('x')
print(f'fixture|{os.getpid()}|{len(values)}|{sys.implementation.name}')
"""}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            first = native_session(ws)
            submit(ws, first, "a", "run")
            finish(ws, first, "a")
            reply = worker_reply(provider)
            assert reply["status"] == "ok"
            _, pid, length, runtime = reply["text"].strip().split("|")
            assert (length, runtime) == ("1", "cpython")
            process = psutil.Process(int(pid))
            assert process.ppid() == host.proc.pid
            assert "VARIANT1_RUST_HOST_MODE" not in process.environ()
            assert marker.read_text() == "x"
        with host.ws() as ws:
            assert native_session(ws) == first
            submit(ws, first, "a", "no replay")
            frame(ws, "chat:rejected", ticket_id="a")
            assert marker.read_text() == "x"
            submit(ws, first, "b", "again")
            finish(ws, first, "b")
            assert f"fixture|{pid}|2|cpython" in worker_reply(provider)["text"]
            ws.send('{"type":"chat:session:new","request_id":"second"}')
            second = frame(ws, "chat:session")["navigation"]["effective_id"]
            submit(ws, second, "c", "other")
            finish(ws, second, "c")
            second_pid = int(worker_reply(provider)["text"].split("|")[1])
            assert second_pid != int(pid)
            assert "|1|cpython" in worker_reply(provider)["text"]
            child = psutil.Process(second_pid)
            assert marker.read_text() == "xxx"
        host.shutdown()
        assert not child.is_running() and not process.is_running()
        assert len(provider.calls) == 6


def test_native_agent_crash_after_effect_is_never_replayed(tmp_path, provider):
    provider.tool = {"code": "from pathlib import Path; import os; Path('once').open('a').write('x'); os._exit(17)"}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            submit(ws, sid, "exit", "write once")
            frame(ws, "done", status="error", durable=True)
            frame(ws, "run:settled")
            assert (tmp_path / "once").read_text() == "x"
            assert len(provider.calls) == 1
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            submit(ws, sid, "exit", "write once")
            frame(ws, "chat:rejected", ticket_id="exit")
            assert (tmp_path / "once").read_text() == "x" and len(provider.calls) == 1
        host.shutdown()


@pytest.mark.parametrize("mode", ["adapter", "native"])
def test_inspection_runtime_scope_and_public_result_shape(tmp_path, mode):
    with running(tmp_path, mode=mode) as host:
        with host.ws() as ws:
            frame(ws, "hello")
            ws.send('{"type":"chat:sessions"}')
            sid = frame(ws, "chat:sessions")["active_id"]
            ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
            frame(ws, "chat:session")
            for query, expected in [("work:get", "work:snapshot"), ("work:events", "work:events"), ("work:jobs", "work:jobs")]:
                ws.send(json.dumps({"type": query, "chat_id": "spoof", "request_id": query}))
                data = frame(ws, expected, request_id=query)
                assert data["chat_id"] == sid
                if expected == "work:snapshot":
                    assert data["runtime"]["started"]
                    assert "database" not in data["runtime"]
        host.shutdown()


def inventory(ws):
    ws.send('{"type":"kernel:inventory:get","request_id":"inventory"}')
    return frame(ws, "kernel:inventory:result", request_id="inventory")["items"]


def test_native_project_and_worker_ownership(tmp_path, provider):
    chosen = tmp_path / "a project"
    chosen.mkdir()
    provider.tool = {"code": "from pathlib import Path; print('at', Path.cwd().name)"}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            for operation in [{"type": "chat:session:rename", "title": "My project"},
                              {"type": "chat:session:pin", "value": True}]:
                ws.send(json.dumps({"id": sid, **operation}))
                row = frame(ws, "chat:sessions")["items"][0]
                assert row["id"] == sid and row["title"] == "My project"
            assert row["pinned"]
            submit(ws, sid, "home", "start")
            finish(ws, sid, "home")
            first, = inventory(ws)
            old_worker = psutil.Process(first["pid"])
            assert first["chat_id"] == sid
            for target, ok in [(str(chosen / "absent"), False), (str(chosen), True)]:
                ws.send(json.dumps({"type": "chat:project:set", "chat_id": sid, "root": target, "request_id": "project"}))
                frame(ws, "chat:project:result", request_id="project", ok=ok, chat_id=sid)
                if not ok:
                    assert old_worker.is_running()
            assert not old_worker.is_running()
            submit(ws, sid, "new", "where")
            finish(ws, sid, "new")
            assert "at a project" in worker_reply(provider)["text"]
            new, = inventory(ws)
            assert new["generation"] > first["generation"]
            for generation, ok in [(first["generation"], False), (new["generation"], True)]:
                ws.send(json.dumps({"type": "kernel:release", "request_id": "release", "chat_id": sid, "generation": generation}))
                frame(ws, "kernel:release:result", ok=ok, chat_id=sid)
                assert bool(inventory(ws)) != ok
        host.shutdown()


def test_quit_during_native_cell_releases_child_and_never_replays(tmp_path, provider):
    provider.tool = {"code": "import os,time; from pathlib import Path; Path('pid').write_text(str(os.getpid())); time.sleep(120)"}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            submit(ws, sid, "sleep", "long cell")
            frame(ws, "start")
            deadline = time.monotonic() + 8
            while time.monotonic() < deadline and not (tmp_path / "pid").exists():
                time.sleep(.02)
            process = psutil.Process(int((tmp_path / "pid").read_text()))
            assert process.ppid() == host.proc.pid
            host.shutdown()
        assert not process.is_running() and len(provider.calls) == 1
        assert not host.record.exists()


def test_native_category_broker_and_rehydrated_calls(tmp_path, provider):
    project = tmp_path / "work"
    project.mkdir()
    text = "βeta\r\nनमस्ते\rsnow\n"
    (project / "notes.txt").write_bytes(text.encode())
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            ws.send(json.dumps({"type": "chat:project:set", "chat_id": sid, "root": str(project), "request_id": "work"}))
            binding = frame(ws, "chat:project:result", ok=True, request_id="work")
            provider.tool = {"category": "build"}
            submit(ws, sid, "select", "mount")
            finish(ws, sid, "select")
            assert worker_reply(provider)["category_id"] == "build"
            assert inventory(ws) == []
            provider.tool = {"code": """
import sys
file_result = tools.read_file(path="notes.txt", offset=1, limit=2)
assert file_result.schema == "variant1.file-read-result.v2"
print(file_result.next_offset, file_result.text)
command_result = await tools.run_command.async_(argv=[sys.executable, "-c", "from pathlib import Path; print(Path.cwd().name)"], timeout=10)
print(command_result["exit_code"], command_result["stdout"].strip())
"""}
            submit(ws, sid, "use", "read file and run command")
            start = frame(ws, "start", session_id=sid, ticket_id="use")
            call = frame(ws, "activity", event="tool:start", run_id=start["run_id"])
            frame(ws, "activity", event="tool:result", call_id=call["call_id"], status="ok")
            done = frame(ws, "done", status="ok", durable=True, ticket_id="use")
            frame(ws, "run:settled", ticket_id="use")
            result = worker_reply(provider)
            assert result["execution_id"] == call["call_id"]
            assert "3 βeta" in result["text"] and "नमस्ते" in result["text"]
            assert "0 work" in result["text"]
            receipt = done["receipt"]
            assert (receipt["tool_calls"], receipt["llm_calls"], receipt["prompt_tokens"]) == (1, 2, 628)
            assert receipt["settled"] and receipt["run_id"] == start["run_id"]
            item, = inventory(ws)
            assert item["resources"]["process"]["pid"] == item["pid"]
            ws.send('{"type":"kernel:namespace","request_id":"names"}')
            assert "file_result" in frame(ws, "kernel:namespace", request_id="names")["names"]
            ws.send('{"type":"kernel:get","request_id":"info"}')
            snapshot = frame(ws, "kernel:snapshot", request_id="info")
            assert snapshot["runtime_chat_id"] == sid and snapshot["status"]["pid"] == item["pid"]
            ws.send(json.dumps({"type": "kernel:history", "request_id": "last", "chat_id": sid, "tail": 1}))
            row, = frame(ws, "kernel:history", request_id="last")["items"]
            assert row["execution_id"] == result["execution_id"]
            assert row["workspace_revision"] == binding["project_revision"]
            ws.send(json.dumps({"type": "session:settings:get", "session_id": sid, "request_id": "route"}))
            route = frame(ws, "session:settings:snapshot", request_id="route", session_id=sid, pending=False)
            assert route["route"]["model"] == "test-A"
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as other:
            frame(other, "hello", view_role="detached_chat", view_chat_id=sid)
            other.send('{"type":"browser:host:register"}')
            frame(other, "error", error="detached_chat_browser_host_forbidden")
            other.send(json.dumps({"type": "chat:session:get", "id": sid}))
            message = frame(other, "chat:session")["session"]["messages"][-1]
            step, = message["steps"]
            assert step["label"] == "Python" and step["call_id"] == result["execution_id"]
            assert step["status"] == "ok"
            assert len(provider.calls) == 4
        host.shutdown()


def execution(ws, chat, kind, *, outcome="accepted", **kwargs):
    family, op = kind.split(":")
    key = secrets.token_hex(6)
    ws.send(json.dumps({"type": kind, "chat_id": chat, "request_id": key, **kwargs}))
    response = frame(ws, f"{family}:{outcome}", request_id=key, chat_id=chat)
    if outcome == "accepted":
        assert response["operation"] == op and response["result"]["chat_id"] == chat
        return response["result"]
    return response


def test_native_execution_chat_ownership_wait_and_shutdown(tmp_path):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            first = native_session(ws)
            ws.send('{"type":"chat:session:new","request_id":"next"}')
            second = frame(ws, "chat:session")["navigation"]["effective_id"]
            hold = [sys.executable, "-c", "import time;time.sleep(120)"]
            ws.send(json.dumps({"type": "process:start", "command": hold, "chat_id": first}))
            frame(ws, "process:rejected", request_id="", chat_id=first)
            invalid = execution(ws, "unknown", "process:start", command=hold, outcome="rejected")
            assert invalid["reason_code"] == "execution_chat_unknown"
            process = execution(ws, first, "process:start", command=hold, owner={"kind": "chat", "id": second})
            assert process["owner"]["id"] == first
            assert Path(process["recipe"]["cwd"]).samefile(tmp_path)
            pid = process["id"]
            for op in ("get", "logs", "stop"):
                attempt = execution(ws, second, "process:" + op, process_id=pid, outcome="rejected")
                assert attempt["reason_code"] == "ExecutionScopeMismatch"
            assert not execution(ws, second, "execution:get", outcome="snapshot")["processes"]
            ws.send(json.dumps({"type": "process:wait", "process_id": pid, "request_id": "wait",
                                "chat_id": first, "timeout": 30}))
            ws.send(json.dumps({"type": "process:stop", "process_id": pid, "request_id": "stop", "chat_id": first}))
            replies = [frame(ws, "process:accepted", chat_id=first) for _ in range(2)]
            assert {r["request_id"] for r in replies} == {"wait", "stop"}
            assert all(r["result"]["state"] == "terminated" for r in replies)
            terminal = execution(ws, second, "terminal:open", argv=hold, force_pipe_fallback=True)
            denied = execution(ws, first, "terminal:write", terminal_id=terminal["id"], data="no", outcome="rejected")
            assert denied["reason_code"] == "ExecutionScopeMismatch"
            with host.ws(f"&view_role=detached_chat&view_chat_id={first}") as detached:
                frame(detached, "hello", view_chat_id=first)
                detached.send(json.dumps({"type": "terminal:get", "terminal_id": terminal["id"], "chat_id": second}))
                frame(detached, "error", error="detached_chat_owner_mismatch")
            children = psutil.Process(host.proc.pid).children(recursive=True)
            assert children
            host.shutdown()
        assert all(not p.is_running() for p in children)


def test_native_peer_discovery_is_bound_to_the_worker_chat(tmp_path, provider):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            first = native_session(ws)
            ws.send('{"type":"chat:session:new","request_id":"peer"}')
            second = frame(ws, "chat:session")["navigation"]["effective_id"]
            provider.tool = {"category": "operate", "code": """
mine = peers.self()
rows = await peers.list.async_()
assert [row['peer_id'] for row in rows if row['is_self']] == [mine['peer_id']]
print(mine['peer_id'])
"""}
            for sid in (first, second):
                submit(ws, sid, sid, "identify")
                finish(ws, sid, sid)
                result = worker_reply(provider)
                assert result["status"] == "ok", result["text"]
                assert result["text"].strip() == "chat:" + sid
            assert len(provider.calls) == 4
        host.shutdown()

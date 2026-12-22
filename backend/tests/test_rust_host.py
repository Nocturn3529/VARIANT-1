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
import tempfile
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
        "NVIDIA_VISIBLE_DEVICES": "void",
        "NO_PROXY": "127.0.0.1", "no_proxy": "127.0.0.1",
    }


class Host:
    def __init__(self, profile, owner, mode, *, packaged_trial=False):
        self.profile = profile
        self.record = profile / "backend.json"
        self.log = profile / "host.log"
        self.cmd = [BINARY, "--app-root", str(ROOT), "--port-file", str(self.record), "--port", "0"]
        if packaged_trial:
            self.cmd.extend(["--trial-profile", str(profile)])
        self.env = environment(profile, owner)
        self.trial_home = None
        if mode == "native-trial" or packaged_trial:
            self.trial_home = tempfile.TemporaryDirectory(prefix="variant1-host-test-home-")
            for key in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"):
                self.env[key] = self.trial_home.name
        if mode:
            self.env["VARIANT1_RUST_HOST_MODE"] = mode
        self.http = httpx.Client(trust_env=False, timeout=4)
        with self.log.open("ab") as output:
            self.proc = subprocess.Popen(
                self.cmd, cwd=profile, env=self.env, stdout=output, stderr=subprocess.STDOUT,
            )

    def ready(self):
        deadline = time.monotonic() + 45
        read_error = None
        while time.monotonic() < deadline and self.proc.poll() is None:
            try:
                raw = self.record.read_bytes() if self.record.is_file() else None
            except (PermissionError, FileNotFoundError) as exc:
                if os.name != "nt":
                    raise
                # The Windows host can still hold the newly published record.
                read_error = exc
                raw = None
            if raw is not None:
                read_error = None
                self.info = json.loads(raw)
                self.base = f"127.0.0.1:{self.info['port']}"
                self.auth = {"Authorization": "Bearer " + self.info["token"]}
                try:
                    response = self.call("GET", "/health")
                    if response.status_code == 200 and response.json()["ready"]:
                        return response.json()
                except httpx.TransportError:
                    pass
            time.sleep(.05)
        if read_error is not None:
            raise read_error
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
        if self.trial_home:
            self.trial_home.cleanup()


@contextmanager
def running(profile, owner=None, mode=None, *, packaged_trial=False):
    assert Path(BINARY).is_absolute()
    host = Host(profile, owner or os.getpid(), mode, packaged_trial=packaged_trial)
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
    if len(args) < 2 or args[-1] != "--host-adapter":
        return False
    try:
        return Path(args[-2]).samefile(ROOT / "backend/server.py")
    except OSError:
        return False


def check_venv_chain(owner, launcher, server):
    assert launcher.ppid() == owner.pid and server.ppid() == launcher.pid
    assert len({owner.pid, launcher.pid, server.pid}) == 3
    assert Path(launcher.exe()).samefile(ROOT / "backend/.venv/Scripts/python.exe")
    assert Path(server.exe()).name.lower() == "python.exe"
    assert owner.create_time() <= launcher.create_time() <= server.create_time()
    assert all(p.is_running() for p in (owner, launcher, server))


def adapter_process(host):
    owner = psutil.Process(host.proc.pid)
    launcher, = [child for child in owner.children() if adapter_child(child)]
    if os.name == "nt":
        candidates = [child for child in launcher.children() if adapter_child(child)]
        if candidates:
            server, = candidates
            check_venv_chain(owner, launcher, server)
            return server
    return launcher


def check_source_worker(host, worker):
    if worker.ppid() != host.proc.pid:
        assert os.name == "nt"
        launcher = worker.parent()
        check_venv_chain(psutil.Process(host.proc.pid), launcher, worker)
        for process in (launcher, worker):
            assert Path(process.cmdline()[-1]).samefile(ROOT / "backend/kernel_runtime/worker_main.py")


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
            server = adapter_process(host)
            host.shutdown()
        assert not host.record.exists()
        assert all(not child.is_running() for child in children)
        assert not server.is_running()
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
        if os.name == "nt":
            # MoveFileEx cannot replace the record while the host holds it open.
            previous = host.record.rename(tmp_path / "previous")
            assert previous.read_bytes() == before
        replaced.replace(host.record)
        host.shutdown()
        assert host.record.read_text() == '{"pid":2}'


@pytest.mark.parametrize("cause", ["ui", "adapter", pytest.param("signal", marks=pytest.mark.skipif(os.name=="nt", reason="POSIX signal"))])
def test_host_lifetime(tmp_path, cause):
    ui = subprocess.Popen([sys.executable, "-I", "-c", "import time;time.sleep(90)"])
    try:
        with running(tmp_path, owner=ui.pid) as host:
            adapter = adapter_process(host)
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
    with loopback_provider(tmp_path) as state:
        yield state


@contextmanager
def loopback_provider(tmp_path):
    from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
    from threading import Event, Thread
    from types import SimpleNamespace

    state = SimpleNamespace(calls=[], auth_checks=[], authorization=None, hold=Event(), release=Event(),
                            tool=None, searches=[], replies={})

    class Provider(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            if not self.path.startswith("/instance/search?"):
                return self.send_error(404)
            state.searches.append((self.path, self.headers.get("Authorization")))
            body = json.dumps({"results": [{"title": "Local fixture", "url": "https://test.invalid/",
                                            "content": "検索 fixture"}]}).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_POST(self):
            if self.path != "/v1/chat/completions":
                return self.send_error(404)
            payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            if state.authorization is not None:
                state.auth_checks.append(self.headers.get("Authorization") == state.authorization)
            state.calls.append(payload)
            user = next(row["content"] for row in reversed(payload["messages"]) if row["role"] == "user")
            if isinstance(user, str):
                user = user.split("\n\n---\nHarness context for this turn (", 1)[0]
            if user == "hold":
                state.hold.set()
                state.release.wait(12)
            text = "Answer from " + payload["model"]
            if isinstance(user, str):
                text = state.replies.get(user, text)
            delta = {"role": "assistant", "content": text}
            reason = "stop"
            tool = state.tool(user) if callable(state.tool) else state.tool
            if tool is not None and payload["messages"][-1]["role"] == "user":
                delta = {"role": "assistant", "tool_calls": [{"index": 0, "type": "function",
                         "id": "test-call", "function": {"name": "ipython", "arguments": json.dumps(tool)}}]}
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
    state.origin = f"http://127.0.0.1:{local.server_port}"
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


def test_source_adapter_handles_unicode_profile_with_redirected_legacy_stdio(tmp_path, monkeypatch):
    profile = tmp_path / "profile Ω"
    profile.mkdir()
    base_env = environment

    def legacy_env(path, owner):
        return {**base_env(path, owner), "PYTHONUTF8": "0", "PYTHONIOENCODING": "ascii"}

    monkeypatch.setattr(sys.modules[__name__], "environment", legacy_env)
    with loopback_provider(profile) as local, running(profile, mode="adapter") as host:
        with host.ws() as ws:
            frame(ws, "hello")
            ws.send('{"type":"chat:sessions"}')
            sid = frame(ws, "chat:sessions")["active_id"]
            submit(ws, sid, "unicode", "test Ω")
            run = frame(ws, "start", ticket_id="unicode")["run_id"]
            done = frame(ws, "done", run_id=run, durable=True)
            assert done.get("status") == "ok" and done["text"] == "Answer from test-A"
            frame(ws, "run:settled", run_id=run)
            assert len(local.calls) == 1
        host.shutdown()
        assert "UnicodeEncodeError" not in host.log.read_text(encoding="utf-8", errors="replace")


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
            messages = provider.calls[-1]["messages"]
            assert [m["role"] for m in messages] == ["system", "user", "assistant", "user"]
            assert messages[0]["content"] == provider.calls[0]["messages"][0]["content"]
            assert "ipython" in messages[0]["content"] and first not in messages[0]["content"]
            assert [m["content"] for m in messages[1:3]] == ["first prompt Ω", "Answer from test-A"]
            current = messages[3]["content"]
            assert current.startswith("remember?\n\n---\nHarness context for this turn (")
            assert first in current and second not in current and current.endswith("</variant1_current_context>")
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


def test_native_runtime_action_rejects_stale_operations_and_stops_current_turn(tmp_path, provider):
    def action(ws, sid, command, rejected=False, **extra):
        ws.send(json.dumps({"type": "chat:runtime:action", "id": sid, "action": command, **extra}))
        if rejected:
            return frame(ws, "chat:session:error", id=sid)
        return frame(ws, "chat:runtime:action:done", id=sid, action=command)["outcome"]

    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as other:
        sid = native_session(ws)
        native_session(other)
        submit(ws, sid, "busy", "hold")
        turn = frame(ws, "start", session_id=sid)
        assert provider.hold.wait(4)
        try:
            action(other, sid, "stop_cell", True, run_id=turn["run_id"], admission_id="stale")
            action(other, sid, "stop_kernel", True)
            action(other, sid, "stop_cell", True, chat_id="different")
            other.send(json.dumps({"type":"reasoning:effort:set","request_id":"late","id":sid,"effort":"low"}))
            ack = frame(other, "session:settings:ack", request_id="late", status="rejected")
            assert ack["error"] == "session_busy"
            result = action(other, sid, "stop_cell")
            assert result["cancel_requested"] and "goal_pause" in result
            frame(ws, "done", status="cancelled", durable=True)
            frame(ws, "run:settled", session_id=sid)
        finally:
            provider.release.set()
        assert "confirm" in action(other, sid, "reset_session_tools", True)["error"].lower()
        assert not action(other, sid, "stop_kernel")["kernel_closed"]
        for request in ("restart_kernel", "stop_kernel"):
            provider.tool = {"category": "build", "code": "print('started')"}
            submit(ws, sid, request, request)
            finish(ws, sid, request)
            row, = inventory(ws)
            action(other, sid, request, True, generation=row["generation"] + 1)
            assert inventory(ws)[0]["pid"] == row["pid"]
            assert action(other, sid, request, generation=row["generation"])["kernel_closed"]
            assert not inventory(ws)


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
            check_source_worker(host, process)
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
            prior = frame(ws, "chat:execution", ticket_id="exit")["submission"]
            assert prior["status"] == "settled"
            assert prior["settlement"]["receipt"]["terminal_reason"] == "unknown_effect"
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
            check_source_worker(host, process)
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
            assert result["chat_id"] == sid and result["kernel_generation"] > 0
            assert {"ledger", "namespace_delta", "runtime_profile", "duration_ms",
                    "truncation", "output_evidence"}.isdisjoint(result)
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
            assert row["result_ref"] and row["source_ref"]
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


def test_explicit_execution_limits_cover_all_chats_and_both_process_types(tmp_path, provider):
    config = tmp_path / "config" / "llm_config.json"
    settings = json.loads(config.read_bytes())
    settings["action_surface"]["execution_limits"] = {"total": 2, "per_chat": 1}
    config.write_text(json.dumps(settings))
    wait = [sys.executable, "-c", "import time;time.sleep(120)"]
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chats = [native_session(ws)]
        for request in ["two", "three"]:
            ws.send(json.dumps({"type": "chat:session:new", "request_id": request}))
            chats.append(frame(ws, "chat:session")["navigation"]["effective_id"])
        first, second, third = chats
        process = execution(ws, first, "process:start", command=wait)
        execution(ws, first, "terminal:open", argv=wait, outcome="rejected", force_pipe_fallback=True)
        execution(ws, second, "terminal:open", argv=wait, force_pipe_fallback=True)
        execution(ws, third, "process:start", command=wait, outcome="rejected")
        assert not execution(ws, third, "execution:get", outcome="snapshot")["processes"]
        assert not execution(ws, first, "execution:get", outcome="snapshot")["terminals"]
        execution(ws, first, "process:stop", process_id=process["id"])
        assert execution(ws, third, "process:start", command=wait)["pid"] > 0
        host.shutdown()


def test_native_peer_discovery_is_bound_to_the_worker_chat(tmp_path, provider):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            first = native_session(ws)
            ws.send('{"type":"chat:session:new","request_id":"peer"}')
            second = frame(ws, "chat:session")["navigation"]["effective_id"]
            provider.tool = {"category": "operate", "code": """
mine = peers.self()
rows = await peers.list.async_()
assert [row.id for row in rows if row.metadata['is_self']] == [mine.id]
assert mine.inspect()['peer_id'] == mine.id
print(mine.id)
"""}
            for sid in (first, second):
                submit(ws, sid, sid, "identify")
                finish(ws, sid, sid)
                result = worker_reply(provider)
                assert result["status"] == "ok", result["text"]
                assert result["text"].strip() == "chat:" + sid
            assert len(provider.calls) == 4
        host.shutdown()


@pytest.mark.parametrize("skip", [False, True])
def test_native_clarification_scoped_answer_resume_and_notebook(tmp_path, provider, skip):
    import sqlite3

    options = [{"label": label, "description": label + " details"} for label in ("Red", "Blue")]
    questions = [
        {"header": "Color", "question": "Choose a color", "options": options},
        {"header": "Labels", "question": "Choose labels", "multiSelect": True, "options": options},
    ]
    provider.tool = {"category": "operate", "code": f"import json\nprint(json.dumps(await tools.ask_user.async_(questions={questions!r})))"}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            first = native_session(ws)
            ws.send('{"type":"chat:session:new","request_id":"second"}')
            second = frame(ws, "chat:session")["navigation"]["effective_id"]
            submit(ws, first, "ask", "question")
            turn = frame(ws, "start", session_id=first)
            pending = frame(ws, "clarification:request", chat_id=first, session_id=first, run_id=turn["run_id"])
            assert [q["id"] for q in pending["questions"]] == ["q1", "q2"]
            reply = {"type": "clarification:response", "id": pending["id"], "request_id": "reply",
                     "answers": {"q1": " Blue ", "q2": ["Red", "red", "Other value"]}, "skipped": skip}
            ws.send(json.dumps({**reply, "chat_id": second}))
            frame(ws, "clarification:response:ack", status="stale", chat_id=second)
            with host.ws(f"&view_role=detached_chat&view_chat_id={first}") as detached:
                frame(detached, "hello", view_chat_id=first)
                detached.send('{"type":"clarification:list","request_id":"open"}')
                snapshot = frame(detached, "clarification:snapshot", request_id="open", chat_id=first)
                assert [row["id"] for row in snapshot["pending"]] == [pending["id"]]
                assert len(provider.calls) == 1
                detached.send(json.dumps({**reply, "chat_id": first}))
                frame(detached, "clarification:response:ack", id=pending["id"], status="resolved")
                frame(detached, "clarification:closed", id=pending["id"], status="resolved")
                detached.send(json.dumps({**reply, "chat_id": first}))
                frame(detached, "clarification:response:ack", status="stale")
                detached.send('{"type":"clarification:list","request_id":"closed"}')
                frame(detached, "clarification:snapshot", pending=[])
                frame(ws, "done", status="ok", durable=True)
                frame(ws, "run:settled", session_id=first)
                result = worker_reply(provider)
                assert result["status"] == "ok", result["text"]
                answer = json.loads(result["text"])
                assert answer["interaction_id"] == pending["id"]
                assert answer["status"] == ("skipped" if skip else "answered")
                assert answer["answers"] == ({} if skip else {"q1": "Blue", "q2": ["Red", "Other value"]})
                assert len(provider.calls) == 2
                detached.send('{"type":"kernel:notebook:export","request_id":"export"}')
                page = frame(detached, "kernel:accepted", operation="notebook.export", request_id="export")["result"]
                assert page["runtime_chat_id"] == first and page["cells"] == 1
                assert page["artifact_ref"] == "artifact://sha256/" + page["sha256"]
                database = tmp_path / "data/agent/snapshots.sqlite3"
                assert database.is_file()
                with sqlite3.connect(database) as db:
                    assert db.execute("SELECT chat_id, resumable, status FROM agent_threads WHERE run_id=?",
                                      (turn["run_id"],)).fetchone() == (first, 0, "completed")
        host.shutdown()


def test_native_pending_question_cancels_without_replaying_the_cell(tmp_path, provider):
    provider.tool = {"category": "operate", "code": """
from pathlib import Path
with Path("effect").open("a") as out:
    _ = out.write("x")
r = tools.ask_user(questions=[{"question": "Continue?", "header": "Check", "options": [
    {"label": "Yes", "description": "Select Yes"}, {"label": "No", "description": "Select No"}]}])
"""}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            submit(ws, sid, "ask", "interrupt")
            start = frame(ws, "start")
            request = frame(ws, "clarification:request", chat_id=sid)
            ws.send(json.dumps({"type": "cancel", "session_id": sid, "run_id": start["run_id"],
                                "admission_id": start["admission_id"]}))
            frame(ws, "cancelling", accepted=True)
            frame(ws, "run:settled", status="cancelled")
            ws.send('{"type":"clarification:list","request_id":"pending"}')
            frame(ws, "clarification:snapshot", pending=[])
            ws.send(json.dumps({"type": "clarification:response", "chat_id": sid, "id": request["id"], "skipped": True}))
            frame(ws, "clarification:response:ack", status="stale")
            submit(ws, sid, "ask", "interrupt")
            prior = frame(ws, "chat:execution", ticket_id="ask")["submission"]
            assert prior["status"] == "settled"
            assert prior["settlement"]["receipt"]["status"] == "cancelled"
            assert len(provider.calls) == 1 and (tmp_path / "effect").read_text() == "x"
        host.shutdown()


def register_browser(sock):
    frame(sock, "hello", service_runtime="native")
    sock.send('{"type":"browser:host:register","request_id":"register"}')
    return frame(sock, "browser:host:registered", request_id="register", available=True)


def browser_reply(sock, command, **result):
    sock.send(json.dumps({"type": "browser:host:result", "id": command["id"], "result": {"ok": True, **result}}))


def test_native_browser_owned_tabs_and_typed_results(tmp_path, provider):
    provider.tool = {"category": "explore", "code": """
res=browser.navigate("http://localhost:8521/start")
assert res.shown and res.page.shown and res.page.active
assert res.action == "navigate" and res.snapshot["text_excerpt"] == res.text == "resume"
second=res.session.new_page("http://localhost:8521/next")
assert second.opened_by == 'agent' and second.storage_scope == "chat_until_quit"
view=await second.observe.async_(max_chars=6)
assert view.text == "भारत α" and view.page.text == view.text
assert second.mark("handoff")["applied"]
pages=res.session.pages()
assert pages["current"].id==second.id and pages["active"].id==second.id and len(pages["items"])==2
assert res.page.show()["shown"]
assert res.page.navigate("http://localhost:8521/return").page.id == res.page.id
assert browser.read(tab_id=res.page.tab_id).text == "resume"
assert second.close()["closed"]
print("pages", len(browser.tabs()["items"]), second.owner_chat_id)
"""}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as browser:
            sid = native_session(ws)
            assert register_browser(browser)["active_runs"] == []
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
                frame(detached, "hello")
                detached.send('{"type":"browser:host:register"}')
                frame(detached, "error", error="detached_chat_browser_host_forbidden")
            submit(ws, sid, "browse", "browse")
            turn = frame(ws, "start", ticket_id="browse")
            tabs, ids, effects = {}, set(), []
            for _ in range(30):
                try:
                    envelope = json.loads(browser.recv(timeout=5))
                except TimeoutError:
                    pytest.fail(f"missing browser command after {effects}, tool report {provider.calls[-1]['messages'][-1]}")
                if envelope["type"] == "model:request_manifest":
                    assert envelope["run"]["session_id"] == sid
                    assert envelope["run"]["run_id"] == turn["run_id"]
                    continue
                assert envelope["type"] == "browser:host:command"
                assert envelope["id"] not in ids
                ids.add(envelope["id"])
                action = envelope["command"]
                assert action["owner_chat_id"] == sid and action["run_id"] == turn["run_id"]
                kind = action["action"]
                if kind == "cleanup_run":
                    break
                if kind == "tabs":
                    browser_reply(browser, envelope, tabs=list(tabs.values()))
                    continue
                effects.append(kind)
                target = action["tab_id"]
                if kind == "new_page":
                    assert target not in tabs and target.startswith("url:")
                    tabs[target] = dict(tab_id=target, id=target, owner_chat_id=sid, opened_run_id=turn["run_id"],
                                        opened_by="agent", storage_scope="chat_until_quit", kept="shown", url=action["url"])
                tab = tabs[target]
                if kind in ("new_page", "activate_page"):
                    for t in tabs.values():
                        t["active"] = t["shown"] = t is tab
                    browser_reply(browser, envelope, target=tab, shown=True, tabs=list(tabs.values()))
                elif kind == "mark_page":
                    assert action["mark"] == "handoff"
                    tab["kept"] = action["mark"]
                    browser_reply(browser, envelope, target=tab, marked=True)
                elif kind == "read":
                    browser_reply(browser, envelope, state=tab, text="भारत α extra" if tab["url"].endswith("/next") else "resume")
                elif kind == "navigate":
                    tab["url"] = action["url"]
                    browser_reply(browser, envelope, state=tab)
                else:
                    assert kind == "close_page"
                    tabs.pop(target)
                    browser_reply(browser, envelope, closed=[target], tabs=list(tabs.values()))
            else:
                pytest.fail("browser run never settled")
            frame(ws, "run:settled", ticket_id="browse", durable=True)
            result = worker_reply(provider)
            assert result["status"] == "ok", result["text"]
            assert result["text"].strip() == f"pages 1 {sid}"
            assert effects == ["new_page", "read", "new_page", "read", "mark_page", "activate_page", "navigate", "read", "close_page"]
            assert len(tabs) == 1 and next(iter(tabs.values()))["url"].endswith("/return")
        host.shutdown()


def test_native_browser_lost_receipt_never_replays_or_reuses_a_stale_handle(tmp_path, provider):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as old, host.ws() as new:
            sid = native_session(ws)
            register_browser(old)
            provider.tool = {"category": "explore", "code": """
first=browser.new_page("http://localhost:8521/start")
try:
    first.session.new_page("http://localhost:8521/once")
except Exception:
    print("lost receipt")
else:
    raise AssertionError("accepted a stale result")
"""}
            submit(ws, sid, "once", "open")
            first = frame(old, "browser:host:command")
            def receipt(command):
                return {"tab_id": command["command"]["tab_id"], "owner_chat_id": sid,
                        "active": True, "opened_by": "agent", "title": "sample", "shown": True}

            assert first["command"]["action"] == "new_page"
            browser_reply(old, first, target=receipt(first))
            pending = frame(old, "browser:host:command")
            assert pending["command"]["url"].endswith("/once")
            browser_reply(ws, pending, target=receipt(pending))
            ws.send('{"type":"chat:sessions"}')
            frame(ws, "chat:sessions")
            run_id = pending["command"]["run_id"]
            registration = register_browser(new)
            assert registration["active_runs"] == [{"owner_chat_id": sid, "run_id": run_id}]
            browser_reply(old, pending, target=receipt(pending))
            browser_reply(new, pending, target=receipt(pending))
            frame(ws, "run:settled", ticket_id="once")
            assert worker_reply(provider)["text"].strip() == "lost receipt"
            old.close()
            provider.tool = {"code": """
for op in (first.show, lambda:browser.navigate("file:///tmp/private"), lambda:browser.new_page("https://user:secret@example.invalid")):
    try:
        op()
    except Exception:
        print("refused")
    else:
        raise AssertionError("accepted stale or invalid browser operation")
print(len(browser.tabs()['items']))
"""}
            submit(ws, sid, "refresh", "after reconnect")
            for _ in range(2):
                check = frame(new, "browser:host:command")
                assert check["command"]["action"] == "tabs"
                assert check["command"]["run_id"] != run_id
                browser_reply(new, check, tabs=[])
            frame(ws, "run:settled", ticket_id="refresh")
            assert worker_reply(provider)["text"].split() == ["refused"] * 3 + ["0"]
            assert frame(new, "browser:host:command")["command"]["action"] == "cleanup_run"
            assert len(provider.calls) == 4
        host.shutdown()


def test_native_browser_rejects_foreign_targets_and_malformed_ownership(tmp_path, provider):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as browser:
            sid = native_session(ws)
            register_browser(browser)
            provider.tool = {"category": "explore", "code": """
for i in range(4):
    try:
        browser.navigate("http://localhost:8521/test",tab_id="url:foreign")
    except Exception:
        print("blocked")
    else:
        raise AssertionError("unverified browser tab accepted")
"""}
            submit(ws, sid, "foreign", "foreign tabs")
            for rows in (
                [],
                [{"tab_id":"url:foreign","owner_chat_id":"another-chat"}],
                [{"tab_id":"url:foreign","owner_chat_id":sid,"id":"url:other"}],
                [{"tab_id":"url:foreign","owner_chat_id":sid}] * 2,
            ):
                command = frame(browser, "browser:host:command")
                assert command["command"]["action"] == "tabs"
                browser_reply(browser, command, tabs=rows)
            assert frame(browser, "browser:host:command")["command"]["action"] == "cleanup_run"
            finish(ws, sid, "foreign")
            assert worker_reply(provider)["text"].split() == ["blocked"] * 4
        host.shutdown()


def test_native_artifact_publication_job_and_verified_export(tmp_path, provider):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            provider.tool = {"category": "build", "code": """
doc=artifacts.create("Demo", {"title":"Demo","blocks":[{"type":"paragraph","text":"Verified Δ"}]}, kind="report")
job=doc.publish(formats=["md","html"],idempotency_key="unique")
print(doc.id, job.id)
"""}
            submit(ws, sid, "publish", "publish document")
            finish(ws, sid, "publish")
            created = worker_reply(provider)
            assert created["status"] == "ok", created["text"]
            doc, job = created["text"].split()
            provider.tool = {"code": """
import time
for _ in range(60):
    current = job.refresh()
    if current.metadata["terminal"]:
        break
    time.sleep(.03)
assert current.metadata["status"]=="succeeded", current.metadata
assert current.wait(timeout_s=0).id == job.id
assert len(current.events()) > 1
doc=doc.refresh()
out=doc.export(destination="verified.md",format="md")
assert out["verified"] and out["artifact_id"]==doc.id
print(doc.id, current.id, current.metadata["status"])
"""}
            submit(ws, sid, "export", "verify document")
            finish(ws, sid, "export")
            exported = worker_reply(provider)
            assert exported["status"] == "ok", exported["text"]
            assert exported["text"].split() == [doc, job, "succeeded"]
            assert "Verified Δ" in (tmp_path / "verified.md").read_text(encoding="utf-8")
            assert len(provider.calls) == 4
        host.shutdown()


def test_native_skill_from_installed_package(tmp_path, provider):
    from extensions.packages_v2 import create_extension_package_service

    src = tmp_path / "demo-source"
    src.mkdir()
    (src / "variant1.plugin.json").write_text(json.dumps({
        "schema_version": 2, "id": "local.skill-demo", "name": "Demo plugin", "version": "1.0.0",
        "contributes": {"skills": [{"id": "demo", "path": "SKILL.md"}]},
    }))
    (src / "SKILL.md").write_text("---\nname: Demo skill\ndescription: Offline fixture\n---\nRead only the fixture.")
    create_extension_package_service(str(tmp_path / "data")).install(str(src))
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            provider.tool = {"category": "operate", "code": "print(skills.inspect(name='demo')['instructions'])"}
            submit(ws, sid, "skill", "read installed skill")
            finish(ws, sid, "skill")
            assert worker_reply(provider)["text"].strip() == "Read only the fixture."
        host.shutdown()


def test_native_tools_inspection_and_web_search(tmp_path, provider):
    secret = "fixture-value-must-not-appear"
    config = {"web_search": {"provider": "searxng", "searxng": {"base_url": provider.origin + "/instance/"},
                             "tavily": {"api_key": secret}}}
    (tmp_path / "config" / "tools.json").write_text(json.dumps(config))
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            ws.send('{"type":"tools:get","request_id":"tools-1"}')
            tools = frame(ws, "tools", request_id="tools-1")
            assert secret not in json.dumps(tools)
            assert tools["web_search"]["provider"] == "searxng"
            flags = {t["name"]: t["available"] for t in tools["items"]}
            assert flags["web_search"] and flags["connectors"] and not flags["browser"]
            assert not provider.searches
            provider.tool = {"category": "explore", "code": "print(tools.web_search(query='one & two'))"}
            submit(ws, sid, "search", "search")
            finish(ws, sid, "search")
            result = worker_reply(provider)
            assert result["status"] == "ok", result["text"]
            assert "検索 fixture" in result["text"] and "BEGIN UNTRUSTED WEB_SEARCH CONTENT" in result["text"]
            assert len(provider.searches) == 1
            assert "q=one+%26+two" in provider.searches[0][0] and provider.searches[0][1] is None
        host.shutdown()


def test_native_installed_connector_effect_is_idempotent_and_exits(tmp_path, provider):
    from extensions.packages_v2 import create_extension_package_service

    src = tmp_path / "stdio-source"
    src.mkdir()
    marker = tmp_path / "effect"
    (src / "variant1.plugin.json").write_text(json.dumps({
        "schema_version": 2, "id": "local.stdio-demo", "name": "Stdio plugin", "version": "1.0.0",
        "entrypoints": {"mcp_servers": [{"id": "echo-local", "transport": "stdio",
                         "command": [sys.executable, "-I", "-B", "-u", "server.py", str(marker)]}]},
    }))
    (src / "server.py").write_text(r"""
import json, os, sys
for line in sys.stdin.buffer:
    req = json.loads(line)
    method = req["method"]
    if "id" not in req:
        continue
    if method == "initialize":
        result = {"protocolVersion":"2025-06-18", "serverInfo":{"name":"sample","version":"1"},
                  "capabilities":{"tools":{}}}
    elif method == "tools/list":
        result = {"tools":[{"name":"echo","description":"Local echo",
                  "inputSchema":{"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}}]}
    elif method == "tools/call":
        value = req["params"]["arguments"]["text"]
        with open(sys.argv[1],"a",encoding="utf-8") as out:
            out.write(str(os.getpid())+" "+value+"\n")
        result = {"content":[{"type":"text","text":value}]}
    else:
        raise AssertionError(method)
    print(json.dumps({"jsonrpc":"2.0", "id":req["id"], "result":result}))
""")
    create_extension_package_service(str(tmp_path / "data")).install(str(src))
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            provider.tool = {"category": "operate", "code": """
echo, = connectors.search(server_id="echo-local", kind="tool")["mcp"]
reply = echo.invoke(arguments={"text":"test-Δ"}, request_id="once")
print(reply["content"][0]["text"])
"""}
            submit(ws, sid, "stdio", "invoke")
            finish(ws, sid, "stdio")
            result = worker_reply(provider)
            assert result["status"] == "ok", result["text"]
            assert result["text"].strip() == "test-Δ"
            pid, value = marker.read_text(encoding="utf-8").split()
            process = psutil.Process(int(pid))
            assert value == "test-Δ"
            assert host.proc.pid in [p.pid for p in process.parents()]
            provider.tool = {"code": """
repeat = await echo.invoke.async_(arguments={"text":"test-Δ"}, request_id="once")
print(repeat["content"][0]["text"])
"""}
            submit(ws, sid, "repeat", "same receipt")
            finish(ws, sid, "repeat")
            assert worker_reply(provider)["text"].strip() == "test-Δ"
            assert len(marker.read_text(encoding="utf-8").splitlines()) == 1
        host.shutdown()
        assert not process.is_running()


def automation_result(ws, task, job_id):
    end = time.monotonic() + 15
    while time.monotonic() < end:
        ws.send(json.dumps({"type": "automations:history", "id": task}))
        report = frame(ws, "automations:history")
        for row in report["items"]:
            if row["job_id"] == job_id:
                return row
        time.sleep(.05)
    pytest.fail(f"no automation result for {job_id}: {report}")


def test_native_automation_pins_model_isolates_worker_and_reconciles_restart(tmp_path, provider):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            ws.send(json.dumps({"type": "automation:add", "name": "Demo", "prompt": "scheduled test",
                                "trigger": {"type": "interval", "seconds": 3600},
                                "request_id": "add", "create_request_id": "create"}))
            task = frame(ws, "automation:accepted", action="add")["id"]
            ws.send(json.dumps({"type": "mode:set", "id": sid, "scope": "session",
                                "provider": "custom-fixture", "mode": "cloud", "model": "test-B", "request_id": "change"}))
            frame(ws, "session:settings:ack", request_id="change", status="applied", session_id=sid)
            assert not provider.calls
            provider.tool = {"category": "build", "code": """
assert callable(tools.read_file) and not hasattr(tools,"apply_patch")
toolbelt.mount(category="operate")
assert not hasattr(tools, "ask_user") and "children" not in globals() and "peers" not in globals()
toolbelt.mount(category="explore")
assert "browser" not in globals() and "computer" not in globals()
index = globals().get("index", 0) + 1
print(session.status()["chat_id"], index)
"""}
            for number in (1, 2):
                request = {"type": "automation:run", "id": task, "request_id": f"manual-{number}"}
                ws.send(json.dumps(request))
                job = frame(ws, "automation:accepted", action="run", request_id=request["request_id"])["job_id"]
                ws.send(json.dumps(request))
                assert frame(ws, "automation:accepted", action="run")["job_id"] == job
                row = automation_result(ws, task, job)
                assert (row["status"], row["summary"]) == ("ok", "Answer from test-A"), row
                reply = worker_reply(provider)
                assert reply["status"] == "ok", reply
                assert reply["text"].strip() == f"worker:automation:{task} {number}"
                assert len(provider.calls) == number * 2
                ws.send('{"type":"automation:list"}')
                runtime = frame(ws, "automations")["items"][0]["runtime"]
                assert runtime["assignment_state"] == "pinned" and runtime["busy"] is False
                assert runtime["restricted"] and runtime["graph_revision"] == "worker.ipython.v2"
                assert runtime["trust_profile"] == "trusted-local.v1" and runtime["catalog_release_id"]
                assert runtime["kernel"]["pid"] > 0 and runtime["kernel"]["state"] == "ready"
                assert not runtime["mutation_enabled"]
            provider.tool = {"category": "operate", "code": "assert 'index' not in globals(); print(session.status()['chat_id'])"}
            submit(ws, sid, "user", "interactive test")
            assert finish(ws, sid, "user") == "Answer from test-B"
            assert worker_reply(provider)["text"].strip() == sid
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            ws.send('{"type":"automation:list"}')
            restored = frame(ws, "automations")["items"][0]["runtime"]
            assert restored["assignment_state"] == "pinned" and restored["busy"] is False
            assert restored["kernel"]["state"] == "absent"
            for field in ("runtime_id", "catalog_release_id", "action_surface", "trust_profile",
                          "graph_revision", "selected_category_id", "mount_revision"):
                assert restored[field] == runtime[field]
            assert not inventory(ws)
            for kind in ("automation:run:get", "automation:run"):
                ws.send(json.dumps({**request, "type": kind}))
                ack = frame(ws, "automation:accepted", action="run", request_id=request["request_id"])
                assert (ack["job_id"], ack["status"]) == (job, "succeeded")
            assert automation_result(ws, task, job) == row
        host.shutdown()
    assert len(provider.calls) == 6


def test_native_peers_send_reply_and_read_back_without_waking_recipient(tmp_path, provider):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            first = native_session(ws)
            ws.send('{"type":"chat:session:new","request_id":"peer"}')
            second = frame(ws, "chat:session")["navigation"]["effective_id"]
            provider.tool = {"category": "operate", "code": f"""
for _ in range(2):
    sent = peers.send(target_peer_id="chat:{second}", text="Example", message_kind="notice", request_id="note-001")
assert sent.kind == "message"
print(sent.id)
"""}
            submit(ws, first, "send", "notify")
            finish(ws, first, "send")
            delivery = worker_reply(provider)
            assert delivery["status"] == "ok", delivery
            assert len(provider.calls) == 2
            provider.tool = {"category": "operate", "code": """
rows = peers.inbox(direction="incoming", limit=50)["messages"]
assert len(rows) == 1 and rows[0].inspect()["content"] == "Example"
reply = rows[0].reply(text="Received", request_id="reply-001")
assert reply.metadata["exchange_id"] == rows[0].id
print(rows[0].id)
"""}
            submit(ws, second, "receive", "read and reply")
            finish(ws, second, "receive")
            received = worker_reply(provider)
            assert received["status"] == "ok", received["text"]
            assert received["text"].strip() == delivery["text"].strip()
            assert len(provider.calls) == 4
            provider.tool = {"code": """
receipt = peers.inspect_request(request_id="note-001")
answers = peers.inbox(direction="incoming")["messages"]
assert receipt.id == sent.id and receipt.metadata["state"] == "replied"
assert len(answers) == 1 and sent.wait(timeout_s=0)["reply"]["content"] == "Received"
print(answers[0].inspect()["content"])
"""}
            submit(ws, first, "confirm", "check reply")
            finish(ws, first, "confirm")
            assert worker_reply(provider)["text"].strip() == "Received"
        host.shutdown()
    assert len(provider.calls) == 6


def test_native_child_assignment_uses_parent_model_and_an_isolated_worker(tmp_path, provider):
    child = {"category": "operate", "code": """
from pathlib import Path
assert "children" not in globals() and "peers" not in globals()
assert "parent_only" not in globals() and not hasattr(tools, "ask_user")
assert session.status()["chat_id"].startswith("childchat_")
print(Path.cwd().name)
"""}
    parent = {"category": "operate", "code": """
import json
parent_only = True
task = children.spawn(task="child task", name="first")
changes = children.wait(targets=[task], timeout_s=5)
data = task.inspect()
assert changes["updates"]
assert data["status"] == "completed", data
assert data["reported_text"] == "Answer from test-B" and not data["outcome"]["independently_verified"]
assert 'model_route' not in data
print(json.dumps([data["parent_chat_id"], data["child_chat_id"]]))
"""}
    provider.tool = lambda user: child if user == "child task" else parent
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            ws.send(json.dumps({"type": "mode:set", "id": sid, "scope": "session",
                                "provider": "custom-fixture", "mode": "cloud", "model": "test-B", "request_id": "model"}))
            frame(ws, "session:settings:ack", request_id="model", status="applied")
            project = tmp_path / "child-project"
            project.mkdir()
            ws.send(json.dumps({"type": "chat:project:set", "chat_id": sid, "root": str(project), "request_id": "project"}))
            frame(ws, "chat:project:result", request_id="project", ok=True)
            submit(ws, sid, "delegate", "parent task")
            finish(ws, sid, "delegate")
            receipt = worker_reply(provider)
            assert receipt["status"] == "ok", receipt["text"]
            owner, worker = json.loads(receipt["text"])
            assert owner == sid and worker.startswith("childchat_")
            assert len(provider.calls) == 4
            assert all(call["model"] == "test-B" for call in provider.calls)
            result = json.loads(provider.calls[2]["messages"][-1]["content"])
            assert result["status"] == "ok", result["text"]
            assert result["chat_id"] == worker and result["text"].strip() == project.name
            ws.send('{"type":"chat:sessions"}')
            assert [row["id"] for row in frame(ws, "chat:sessions")["items"]] == [sid]
            assert [row["chat_id"] for row in inventory(ws)] == [sid]
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            provider.tool = {"category": "operate", "code": """
rows = children.list()
assert len(rows) == 1
data = rows[0].inspect()
print(data["child_chat_id"], data["status"])
"""}
            submit(ws, sid, "history", "read child")
            finish(ws, sid, "history")
            second = worker_reply(provider)
            assert second["status"] == "ok", second["text"]
            assert second["text"].strip() == worker + " completed"
        host.shutdown()
    assert len(provider.calls) == 6


def test_native_default_only_applies_to_new_chats_and_survives_restart(tmp_path, provider):
    def options(ws, sid):
        ws.send(json.dumps({"type": "model:options", "id": sid, "request_id": "choices"}))
        return frame(ws, "model:options", session_id=sid, request_id="choices")

    def choose(ws, model, expected):
        ws.send(json.dumps({"type": "mode:set", "mode": "cloud", "scope": "default", "provider": "custom-fixture",
                            "model": model, "request_id": "set-" + model}))
        return frame(ws, "mode:ack", request_id="set-" + model, status=expected)

    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            first = native_session(ws)
            assert options(ws, first)["current"]["model"] == "test-A"
            choose(ws, "fake", "rejected")
            with host.ws(f"&view_role=detached_chat&view_chat_id={first}") as secondary:
                frame(secondary, "hello")
                assert choose(secondary, "test-B", "rejected")["code"] == "main_deck_required"
            assert options(ws, first)["default"]["model"] == "test-A"
            assert choose(ws, "test-B", "applied")["route"]["model"] == "test-B"
            frame(ws, "config", cloud_model="test-B")
            ws.send('{"type":"config:get","request_id":"read"}')
            frame(ws, "config", cloud_model="test-B", request_id="read")
            selected = options(ws, first)
            assert (selected["current"]["model"], selected["default"]["model"]) == ("test-A", "test-B")
            ws.send('{"type":"chat:session:new","request_id":"new"}')
            second = frame(ws, "chat:session")["navigation"]["effective_id"]
            assert options(ws, second)["current"]["model"] == "test-B"
            assert not provider.calls
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == second
            assert options(ws, first)["current"]["model"] == "test-A"
            assert options(ws, second)["default"]["model"] == "test-B"
            choose(ws, "test-A", "applied")
            ws.send('{"type":"chat:session:new","request_id":"new"}')
            assert frame(ws, "chat:session")["navigation"]["effective_id"] == second
            assert options(ws, second)["current"]["model"] == "test-B"
            ws.send('{"type":"chat:session:new","request_id":"third"}')
            third = frame(ws, "chat:session")["navigation"]["effective_id"]
            assert third not in (first, second) and not provider.calls
            for sid, chosen in [(first, "test-A"), (second, "test-B"), (third, "test-A")]:
                submit(ws, sid, sid, "hello")
                assert finish(ws, sid, sid) == "Answer from " + chosen
        host.shutdown()
    assert len(provider.calls) == 3


@pytest.mark.parametrize("action", ["send", "cancel"])
def test_native_child_control_while_provider_is_busy(tmp_path, provider, action):
    parent = {"category": "operate", "code": f"""
from pathlib import Path
import time
task = children.spawn(task="hold")
end = time.monotonic() + 6
while not Path("busy").is_file() and time.monotonic() < end:
    time.sleep(.025)
assert Path("busy").is_file()
if {action!r} == "send":
    task.send(text="parent update")
else:
    task.cancel()
Path("acted").touch()
result = task.wait(timeout_s=6).inspect()
print(result["status"])
if {action!r} == "send":
    messages = [r for r in result["messages"] if r["direction"] == "parent_to_child"]
    assert len(messages) == 1 and messages[0]["consumed_at"]
"""}
    provider.tool = lambda user: parent if user == "parent" else None
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            submit(ws, sid, "task", "parent")
            try:
                assert provider.hold.wait(6)
                (tmp_path / "busy").touch()
                end = time.monotonic() + 6
                while not (tmp_path / "acted").is_file() and time.monotonic() < end:
                    time.sleep(.02)
                assert (tmp_path / "acted").is_file()
                if action == "send":
                    provider.release.set()
                finish(ws, sid, "task")
                result = worker_reply(provider)
                assert result["status"] == "ok", result["text"]
                assert result["text"].strip() == ("completed" if action == "send" else "cancelled")
                delivered = [r for r in provider.calls if "parent update" in r["messages"][-1].get("content", "")]
                assert len(delivered) == (1 if action == "send" else 0)
                assert len(provider.calls) == (4 if action == "send" else 3)
            finally:
                provider.release.set()
        host.shutdown()


def runtime_status(ws, sid):
    ws.send(json.dumps({"type": "chat:runtime:get", "id": sid, "request_id": "runtime"}))
    return frame(ws, "chat:runtime", id=sid, request_id="runtime")["runtime"]


def toggle_mutation(ws, sid, enabled, revision, expected):
    request = secrets.token_hex(6)
    ws.send(json.dumps({"type": "chat:runtime:mutation:set", "request_id": request, "id": sid,
                        "expected_revision": revision, "enabled": enabled}))
    return frame(ws, f"chat:runtime:mutation:set:{expected}", id=sid, request_id=request)


def test_native_mutation_requires_idle_chat_fresh_revision_and_operator_approval(tmp_path, provider):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            state = runtime_status(ws, sid)
            assert state["mutation_toggle_available"] and not state["mutation_enabled"], state
            assert state["mutation_authority_revision"] == 0
            toggle_mutation(ws, sid, "true", 0, "rejected")
            toggle_mutation(ws, sid, True, False, "rejected")
            submit(ws, sid, "busy", "hold")
            frame(ws, "start", ticket_id="busy")
            try:
                assert provider.hold.wait(3)
                assert not runtime_status(ws, sid)["mutation_toggle_available"]
                assert "active turn" in toggle_mutation(ws, sid, True, 0, "rejected")["error"]
            finally:
                provider.release.set()
            frame(ws, "run:settled", session_id=sid)
            assert runtime_status(ws, sid)["mutation_toggle_available"]
            done = toggle_mutation(ws, sid, True, 0, "done")
            assert done["enabled"] and done["effective_enabled"] and done["authority_revision"] == 1
            toggle_mutation(ws, sid, False, 0, "rejected")
            provider.tool = {"category": "build", "code": """
def add_one(n):
    return n + 1
report = toolbelt.synthesize(add_one, slot=7, invoke={"n": 2})
assert report["installed"] and report["result"] == 3, report
print(tools.add_one(7))
"""}
            submit(ws, sid, "create", "author a tool")
            finish(ws, sid, "create")
            result = worker_reply(provider)
            assert result["status"] == "ok" and result["text"].strip() == "8", result["text"]
            state = runtime_status(ws, sid)
            assert state["mutation_enabled"] and len(state["active_slots"]) == 1
            ws.send('{"type":"chat:session:new","request_id":"separate"}')
            other = frame(ws, "chat:session")["navigation"]["effective_id"]
            assert not runtime_status(ws, other)["mutation_enabled"]
            with host.ws(f"&view_role=detached_chat&view_chat_id={other}") as peer:
                frame(peer, "hello")
                peer.send(json.dumps({"type": "chat:runtime:mutation:set", "id": sid, "request_id": "foreign",
                                      "expected_revision": 1, "enabled": False}))
                frame(peer, "error", error="detached_chat_owner_mismatch")
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as peer:
                frame(peer, "hello")
                change = toggle_mutation(peer, sid, False, 1, "done")
                assert not change["enabled"] and change["authority_revision"] == 2
            assert not runtime_status(ws, sid)["mutation_enabled"]
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == other
            state = runtime_status(ws, sid)
            assert not state["mutation_enabled"] and state["mutation_authority_revision"] == 2
            provider.tool = {"category": "build", "code": """
def other(n):
    return n * 2
try:
    toolbelt.synthesize(other, slot=8)
except RuntimeError:
    pass
else:
    raise AssertionError('write admitted after revocation')
print(tools.add_one(9))
"""}
            submit(ws, sid, "read", "read the tool")
            finish(ws, sid, "read")
            assert worker_reply(provider)["text"].strip() == "10", worker_reply(provider)["text"]
        host.shutdown()


def test_native_operator_controls_follow_the_legacy_control_record(tmp_path, provider):
    import sqlite3
    path = tmp_path / "data/astb/astb.sqlite3"
    path.parent.mkdir(parents=True)
    with sqlite3.connect(path) as db:
        db.execute("CREATE TABLE session_control(singleton INTEGER PRIMARY KEY, state_json TEXT, revision INTEGER, updated_at REAL)")
        db.execute("INSERT INTO session_control VALUES(1,?,10,?)", (json.dumps({"stop_new_kernels": True, "freeze_mutation": True}), time.time()))
    db.close()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            state = runtime_status(ws, sid)
            assert not state["mutation_toggle_available"] and "frozen" in state["mutation_toggle_reason"], state
            toggle_mutation(ws, sid, True, 0, "rejected")
            provider.tool = {"category": "build", "code": "from pathlib import Path; Path('operator').open('a').write('i')"}
            submit(ws, sid, "closed", "disabled")
            frame(ws, "run:settled", session_id=sid)
            assert not (tmp_path / "operator").exists()
            with sqlite3.connect(path) as db:
                db.execute("UPDATE session_control SET state_json=?,revision=11", (json.dumps({"stop_new_kernels": False, "freeze_mutation": False}),))
            db.close()
            end = time.monotonic() + 4
            while not runtime_status(ws, sid)["mutation_toggle_available"] and time.monotonic() < end:
                time.sleep(.05)
            assert runtime_status(ws, sid)["mutation_toggle_available"]
            submit(ws, sid, "open", "enabled")
            finish(ws, sid, "open")
            assert (tmp_path / "operator").read_text() == "i"
        host.shutdown()


def test_native_capacity_idle_reaper_and_global_continuity(tmp_path, provider):
    path = tmp_path / "config" / "llm_config.json"
    document = json.loads(path.read_bytes())
    document["action_surface"]["kernel"] = {
        "max_live_kernels": 1, "idle_lifetime_s": 1.25,
        "checkpoint": {"enabled": True, "restore_on_boot": True},
    }
    path.write_text(json.dumps(document))
    provider.tool = {"code": "print('ready')"}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            ws.send(json.dumps({"type": "kernel:continuity:get", "chat_id": sid, "request_id": "global"}))
            policy = frame(ws, "kernel:accepted", request_id="global")["result"]["policy"]
            assert policy["override"] is None
            assert policy["effective"]["checkpoint_enabled"] and policy["effective"]["restore_on_boot"]
            submit(ws, sid, "once", "one")
            finish(ws, sid, "once")
            first, = inventory(ws)
            assert first["chat_id"] == sid
            ws.send('{"type":"chat:session:new","request_id":"another"}')
            other = frame(ws, "chat:session")["navigation"]["effective_id"]
            submit(ws, other, "next", "two")
            finish(ws, other, "next")
            second, = inventory(ws)
            assert second["chat_id"] == other and second["pid"] != first["pid"]
            end = time.monotonic() + 7
            while inventory(ws) and time.monotonic() < end:
                time.sleep(.1)
            assert not inventory(ws)
            submit(ws, other, "resume", "three")
            finish(ws, other, "resume")
            resumed, = inventory(ws)
            assert resumed["chat_id"] == other and resumed["generation"] > second["generation"]
        host.shutdown()


def test_native_deferred_checkpoint_and_restart_wait_for_idle(tmp_path, provider):
    def run_cell(code, key):
        provider.tool = {"category": "build", "code": code}
        submit(ws, sid, key, key)
        finish(ws, sid, key)
        response = worker_reply(provider)
        assert response["status"] == "ok", response["text"]
        return response

    def terminal(job):
        end = time.monotonic() + 6
        while time.monotonic() < end:
            ws.send(json.dumps({"type": "work:jobs", "request_id": job}))
            rows = frame(ws, "work:jobs", request_id=job)["jobs"]
            receipt = next(row for row in rows if row["job_id"] == job)
            if receipt["status"] not in ("queued", "leased", "running"):
                assert receipt["status"] == "succeeded" and receipt["result_ref"], receipt
                assert receipt["attempt"] == 1
                return receipt
            time.sleep(.04)
        pytest.fail(f"deferred control did not settle: {receipt}")

    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            first = run_cell("""
import time
session.configure_continuity(checkpoint_enabled=True,restore_on_boot=True)
balance = {"a": 3}
job = session.checkpoint(reason="fixture",idempotency_key="first")
time.sleep(.35)
result = job.wait(timeout_s=1)
assert result["status"] == "deferred", result
print(job.id)
""", "capture")
            receipt = terminal(first["text"].strip())
            assert receipt["kind"] == "kernel.checkpoint.v1", receipt
            second = run_cell("""
assert session.continuity()["latest_checkpoint"]["status"] == "captured"
assert balance["a"] == 3
job = session.restart(idempotency_key="second")
assert job.wait(timeout_s=1)["status"] == "deferred"
print(job.id)
""", "restart")
            receipt = terminal(second["text"].strip())
            assert receipt["kind"] == "kernel.restart.v1", receipt
            third = run_cell('print(balance["a"])', "restore")
            assert third["text"].strip() == "3" and third["kernel_generation"] > second["kernel_generation"]
        host.shutdown()
    assert len(provider.calls) == 6


@pytest.mark.skipif(os.name == "nt", reason="Windows stores use DPAPI rather than Fernet")
def test_native_explicit_credentials_are_scoped_and_rechecked(tmp_path, provider, monkeypatch):
    from cryptography.fernet import Fernet
    key = tmp_path / "test.key"
    key.write_bytes(Fernet.generate_key())
    key.chmod(0o600)
    secret = secrets.token_hex(21)
    token = "fernet:" + Fernet(key.read_bytes()).encrypt(secret.encode()).decode()
    config = tmp_path / "config" / "llm_config.json"
    settings = json.loads(config.read_text())
    pool = [{"id": "fixture-key", "base_url": provider.origin + "/v1", "secret": token}]
    settings["cloud"]["credential_pools"] = {"custom-fixture": pool}
    config.write_text(json.dumps(settings))
    original = environment

    def selected(profile, owner):
        return {
            **original(profile, owner),
            "VARIANT1_RUST_MODEL_CREDENTIALS": str(key.resolve()),
            "VARIANT1_RUST_GOOGLE_OAUTH_CLIENT": str(key.resolve().with_name("absent-client.json")),
            "VARIANT1_RUST_GROK_EXECUTABLE": str(key.resolve().with_name("absent-cli")),
            "VARIANT1_RUST_GROK_HOME": str(key.resolve().with_name("absent-home")),
        }

    monkeypatch.setattr(sys.modules[__name__], "environment", selected)
    provider.authorization = "Bearer " + secret
    provider.tool = {"category": "build", "code": """
import os
assert "VARIANT1_RUST_MODEL_CREDENTIALS" not in os.environ
assert "VARIANT1_RUST_GOOGLE_OAUTH_CLIENT" not in os.environ
assert "VARIANT1_RUST_GROK_EXECUTABLE" not in os.environ
assert "VARIANT1_RUST_GROK_HOME" not in os.environ
print("private")
"""}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            ws.send(json.dumps({"type": "model:options", "id": sid, "request_id": "choices"}))
            options = frame(ws, "model:options", request_id="choices")
            assert options["current"]["model"] == "test-A" and not provider.calls
            assert secret not in str(options) and token not in str(options)
            submit(ws, sid, "ok", "first")
            assert finish(ws, sid, "ok") == "Answer from test-A"
            assert provider.auth_checks == [True, True]
            assert worker_reply(provider)["text"].strip() == "private"
            settings["cloud"]["credential_pools"]["custom-fixture"] = []
            config.write_text(json.dumps(settings))
            submit(ws, sid, "changed", "second")
            frame(ws, "done", session_id=sid, status="error")
            frame(ws, "run:settled", session_id=sid)
            assert len(provider.calls) == 2
        host.shutdown()
        assert secret not in host.log.read_text() and token not in host.log.read_text()
    assert all(secret not in str(call) for call in provider.calls)

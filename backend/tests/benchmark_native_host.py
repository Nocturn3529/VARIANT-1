"""Offline source-host comparison. Invoke explicitly from the checkout.

backend/.venv/bin/python -IB backend/tests/benchmark_native_host.py \
  --rust-host /absolute/path/to/variant1-host --chats 1 4 8 --rounds 4 > report.json

Each pair uses fresh profiles and the same scripted loopback provider. Keep the
machine idle for timing runs. A debug host or a single pair is useful for parity
checks only. No browser, account, existing profile or installed model is needed.

Startup measures spawn through ready /health, including 20 ms readiness polling.
Setup includes the WebSocket and workspace bindings. Cold and warm batches
start together at a barrier, ending at the last run:settled. The per-chat tool
round trip spans the scripted tool request through receipt by the local model.
Inventory and proof checks run outside these batches. RSS sums can count shared
pages more than once. Quit spans authenticated shutdown through process exit.
"""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager, suppress
from hashlib import file_digest, sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import math
import os
from pathlib import Path
import platform
import secrets
from statistics import median
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Barrier, Lock, Thread
from time import perf_counter, sleep
from urllib.parse import urlencode

import httpx
import psutil
from websockets.sync.client import connect


ROOT = Path(__file__).resolve().parents[2]
PYTHON = ROOT / "backend/.venv" / ("Scripts/python.exe" if os.name == "nt" else "bin/python")
SERVER = ROOT / "backend/server.py"
MODEL = "fixture-v1"
PROVIDER = "custom-loopback"
FILENAME = "नमस्ते-Ω.txt"
PHASES = ("cold", "warm")
TIMEOUT = 90


def require(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def milliseconds(since, end=None):
    return round(1000 * ((end if end is not None else perf_counter()) - since), 3)


def digest(text):
    return sha256(text.encode("utf-8")).hexdigest()


def fixture(index):
    return (f"chat {index} βeta\r\nनमस्ते 🪴\r", f"東京 e\u0301\nfin {index}")


def expected(index, phase):
    parts = fixture(index)
    first = phase == "cold"
    text = parts[0 if first else 1]
    return {
        "schema": "variant1.file-read-result.v2", "offset": 1 if first else 3,
        "end": 2 if first else 4, "next_offset": 3 if first else None, "total_lines": 4,
        "complete_file": False, "text": text, "selected_sha256": digest(text),
        "source_sha256": digest("".join(parts)), "full_sha256": digest("".join(parts)),
        "chat": index, "turn": 1 if first else 2, "runtime": "cpython",
    }


def cell(index, phase):
    if phase == "cold":
        code = f"""
import os, sys, json
from pathlib import Path
assert '_bench' not in globals()
_bench = [{index}]
_first = tools.read_file(path={FILENAME!r}, offset=1, limit=2)
assert type(_first).__name__ == 'Variant1FileReadResult'
_read = _first
"""
    else:
        code = f"""
assert _bench == [{index}] and _first.next_offset == 3
_bench.append('continued')
_read = tools.read_file(path={FILENAME!r}, offset=_first.next_offset, limit=2)
assert type(_read) is type(_first) and _read.path == _first.path
"""
    return code + f"""
assert Path.cwd().name == 'workspace-{index}'
with open("effects", "a", encoding="ascii") as _out:
    _ = _out.write("{phase}\\n")
_result = {{k: getattr(_read, k) for k in (
    'schema','offset','end','next_offset','total_lines','complete_file','text',
    'selected_sha256','source_sha256','full_sha256')}}
_result.update(pid=os.getpid(), chat=_bench[0], turn=len(_bench), runtime=sys.implementation.name)
print("V1BENCH " + json.dumps(_result, ensure_ascii=True, sort_keys=True))
"""


class Turn:
    def __init__(self, index, phase):
        self.index, self.phase = index, phase
        self.tag = f"bench_{index}_{phase}"
        self.call = f"call_{self.tag}"
        self.answer = f"Verified {self.tag}"
        self.issued = self.received = self.pid = self.execution = self.run = None
        self.observed = self.projection = self.result_bytes = None
        self.submitted = self.settled = None

    def respond(self, messages):
        if self.issued is None:
            require(not messages, f"{self.tag} unexpected model history")
            self.issued = perf_counter()
            args = {"category": "build", "code": cell(self.index, self.phase)}
            return {"tool_calls": [{"index": 0, "id": self.call, "type": "function",
                                    "function": {"name": "ipython", "arguments": json.dumps(args)}}]}
        require(self.received is None, f"{self.tag} duplicate completion")
        self.received = perf_counter()
        require(len(messages) == 2 and messages[0]["role"] == "assistant"
                and messages[1]["role"] == "tool" and messages[1]["tool_call_id"] == self.call
                and [c["id"] for c in messages[0]["tool_calls"]] == [self.call],
                f"{self.tag} missing, extra or misrouted tool message")
        text = messages[1]["content"]
        self.result_bytes = len(text.encode())
        self.projection = "text"
        if text.lstrip().startswith("{"):
            result = json.loads(text)
            require(result.get("status") == "ok", f"{self.tag} tool status {result.get('status')}")
            self.execution = result["execution_id"]
            self.projection = "json"
            text = result["text"]
        lines = [s for s in text.splitlines() if s.startswith("V1BENCH ")]
        require(len(lines) == 1, f"{self.tag} missing or repeated worker output")
        observed = json.loads(lines[0].removeprefix("V1BENCH "))
        self.pid = observed.pop("pid")
        require(type(self.pid) is int and self.pid > 1, f"{self.tag} invalid worker identity")
        self.observed = json.dumps(observed, sort_keys=True)
        require(self.observed == json.dumps(expected(self.index, self.phase), sort_keys=True),
                f"{self.tag} structured read mismatch")
        return {"content": self.answer}


class Provider(ThreadingHTTPServer):
    request_queue_size = 32

    def __init__(self, chats):
        super().__init__(("127.0.0.1", 0), Completion)
        self.turns = {(i, phase): Turn(i, phase) for i in range(chats) for phase in PHASES}
        self.lock = Lock()
        self.error = None
        self.calls = 0

    def respond(self, body):
        with self.lock:
            self.calls += 1
            require(not self.error, "provider already failed")
            require(body["model"] == MODEL and body["stream"], "unexpected model request")
            require(any(t["function"]["name"] == "ipython" for t in body["tools"]), "missing ipython")
            messages = body["messages"]
            user = max(i for i, row in enumerate(messages) if row["role"] == "user")
            text = json.dumps(messages[user]["content"])
            matches = [t for t in self.turns.values() if t.tag in text]
            require(len(matches) == 1, "unexpected prompt or cross-chat history")
            return matches[0].respond(messages[user + 1:])

    def check(self):
        if self.error:
            raise RuntimeError(f"fixture rejected request {self.calls}: {self.error}") from self.error


class Completion(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.server.error = RuntimeError("unexpected model discovery")
        self.send_error(400)

    def do_POST(self):
        try:
            require(self.path == "/v1/chat/completions", "unexpected fixture route")
            length = int(self.headers["Content-Length"])
            require(0 < length <= 8 * 1024**2, "invalid request size")
            reply = self.server.respond(json.loads(self.rfile.read(length)))
        except Exception as exc:
            self.server.error = self.server.error or exc
            self.send_error(400, "invalid fixture request")
            return
        finish = "tool_calls" if "tool_calls" in reply else "stop"
        chunks = [
            {"choices": [{"index": 0, "delta": {"role": "assistant", **reply}, "finish_reason": None}]},
            {"choices": [{"index": 0, "delta": {}, "finish_reason": finish}]},
            {"choices": [], "usage": {"prompt_tokens": 314, "completion_tokens": 8, "total_tokens": 322}},
        ]
        common = {"id": "chatcmpl-benchmark", "object": "chat.completion.chunk", "model": MODEL,
                  "created": 1700000000}
        body = "".join(f"data: {json.dumps(common | c)}\n\n" for c in chunks) + "data: [DONE]\n\n"
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body.encode("ascii"))


@contextmanager
def scripted_model(chats):
    with Provider(chats) as provider:
        server = Thread(target=provider.serve_forever, args=(0.05,), daemon=True)
        server.start()
        try:
            yield provider
        finally:
            provider.shutdown()
            server.join(2)
            provider.check()


def prepare(profile, model):
    config = profile / "config"
    config.mkdir()
    settings = config / "llm_config.json"
    doc = json.loads((ROOT / "config/llm_config.default.json").read_bytes())
    doc["mode"] = "cloud"
    doc["local"].update(autostart=False, prewarm=False)
    doc["cloud"].update(provider=PROVIDER, model=MODEL, keys={}, fallback_chain=[], custom_endpoints=[{
        "id": PROVIDER, "name": "Loopback", "model": MODEL, "models": [MODEL],
        "base_url": f"http://127.0.0.1:{model.server_port}/v1", "context_length": 32768,
        "discover_models": False,
    }])
    doc["cloud"][PROVIDER + "_model"] = MODEL
    doc["action_surface"]["support_matrix"].append({
        "profile": "trusted-local.v1", "provider": PROVIDER, "adapter": "openai.*",
        "model": "fixture-*", "status": "developer",
    })
    settings.write_text(json.dumps(doc), encoding="utf-8")
    keep = ("PATH", "SystemRoot", "SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT", "LANG", "LC_ALL")
    return {
        **{key: os.environ[key] for key in keep if key in os.environ},
        **dict.fromkeys(("HOME", "USERPROFILE", "LOCALAPPDATA", "APPDATA", "TMPDIR", "TEMP",
                        "TMP", "VARIANT1_DATA_DIR", "VARIANT1_PROJECT_ROOT"), str(profile)),
        "VARIANT1_CONFIG": str(config), "VARIANT1_LLM_CONFIG": str(settings),
        "VARIANT1_SECRETSTORE_KEY": str(profile / "key"),
        "VARIANT1_UI_PID": str(os.getpid()), "VARIANT1_BACKEND_INSTANCE_ID": secrets.token_hex(16),
        "PYTHONDONTWRITEBYTECODE": "1", "NO_PROXY": "127.0.0.1", "no_proxy": "127.0.0.1",
    }


def living(process):
    try:
        return process.is_running() and process.status() != psutil.STATUS_ZOMBIE
    except psutil.NoSuchProcess:
        return False


class Host:
    def __init__(self, profile, model, rust):
        self.profile, self.model, self.rust = profile, model, rust
        env = prepare(profile, model)
        self.instance = env["VARIANT1_BACKEND_INSTANCE_ID"]
        self.record = profile / "backend.json"
        cmd = [PYTHON, SERVER]
        if rust:
            env["VARIANT1_RUST_HOST_MODE"] = "native"
            cmd = [rust, "--app-root", ROOT]
        self.children = set()
        self.workers = set()
        self.profiles = set()
        self.http = httpx.Client(trust_env=False, timeout=5)
        with (profile / "host.log").open("wb") as log:
            self.start = perf_counter()
            self.proc = subprocess.Popen([*cmd, "--port-file", self.record, "--port", "0"],
                                         cwd=profile, env=env, stdin=subprocess.DEVNULL,
                                         stdout=log, stderr=subprocess.STDOUT)
        self.launcher = self.owner = psutil.Process(self.proc.pid)

    def ready(self):
        while perf_counter() - self.start < TIMEOUT and self.proc.poll() is None:
            if self.record.is_file():
                info = json.loads(self.record.read_bytes())
                if info["pid"] != self.proc.pid:
                    require(os.name == "nt" and not self.rust, "unexpected launcher")
                    self.owner = psutil.Process(info["pid"])
                    require(self.launcher in self.owner.parents() and str(SERVER) in self.owner.cmdline(),
                            "unowned Python server")
                    self.children.add(self.owner)
                require(info["instance_id"] == self.instance
                        and info["ui_pid"] == os.getpid()
                        and abs(self.owner.create_time() - info["process_started_at"]) < 0.01,
                        "host launch identity mismatch")
                port = int(info["port"])
                self.base, self.token = f"127.0.0.1:{port}", info["token"]
                try:
                    health = self.http.get(f"http://{self.base}/health").json()
                    if health["ready"]:
                        require(health["instance_id"] == self.instance
                                and (health.get("host_runtime") == "rust") == bool(self.rust),
                                "unexpected host runtime")
                        return milliseconds(self.start)
                except httpx.TransportError:
                    pass
            sleep(0.02)
        raise RuntimeError(f"host failed readiness, exit={self.proc.poll()}")

    def socket(self, stack, sid=None):
        query = {"token": self.token}
        if sid:
            query.update(view_role="detached_chat", view_chat_id=sid)
        ws = stack.enter_context(connect(f"ws://{self.base}/ws?{urlencode(query)}",
                                         compression=None, proxy=None, close_timeout=2,
                                         max_size=16 * 1024**2, max_queue=1024))
        hello = receive(ws, "hello")
        require(hello["ready"] and (not self.rust or hello.get("service_runtime") == "native"),
                "wrong host or Python adapter selected")
        if sid:
            require(hello["view_chat_id"] == sid, "detached socket not pinned to chat")
        return ws

    def sample(self, workers=()):
        children = {p.pid: p for p in self.owner.children(recursive=True)}
        self.children.update(children.values())
        require(set(workers) <= children.keys(), "unowned worker")
        observed = {children[pid] for pid in workers}
        require(not self.workers or self.workers == observed, "worker process identity changed")
        self.workers = observed
        launchers = {p.ppid() for p in observed} if os.name == "nt" else set()
        for child in children.values():
            args = child.cmdline()
            require("--host-adapter" not in args, "unexpected Python host adapter")
            worker = any(Path(value).name == "worker_main.py" for value in args)
            if child.pid not in launchers:
                require(worker == (child.pid in workers), "unexpected CPython worker process")
        try:
            host = self.owner.memory_info().rss
            return {"host": host,
                    "workers": sum(children[pid].memory_info().rss for pid in workers),
                    "tree": host + sum(p.memory_info().rss for p in children.values())}
        except psutil.Error:
            return None

    def shutdown(self):
        self.children.update(self.owner.children(recursive=True))
        start = perf_counter()
        reply = self.http.post("http://" + self.base + "/shutdown",
                               headers={"Authorization": "Bearer " + self.token})
        require(reply.status_code == 202 and self.proc.wait(timeout=30) == 0, "shutdown failed")
        deadline = perf_counter() + 5
        while any(map(living, self.children)) and perf_counter() < deadline:
            sleep(0.02)
        require(not any(map(living, self.children)), "host left a worker running")
        require(not self.record.exists(), "host left its port record")
        return milliseconds(start)

    def close(self):
        self.http.close()
        if self.proc.poll() is None:
            with suppress(psutil.NoSuchProcess):
                self.children.update(self.owner.children(recursive=True))
            self.proc.terminate()
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)
        for child in self.children:
            with suppress(psutil.NoSuchProcess):
                if living(child):
                    child.kill()
                    child.wait(timeout=5)


def send(ws, kind, **fields):
    ws.send(json.dumps({"type": kind, **fields}))


def receive(ws, kind, **fields):
    deadline = perf_counter() + TIMEOUT
    last = []
    while perf_counter() < deadline:
        event = json.loads(ws.recv(timeout=max(0.01, deadline - perf_counter())))
        name = event["type"]
        if name == kind and all(event.get(k) == v for k, v in fields.items()):
            return event
        require(name not in {"error", "chat:rejected", "chat:queued", "chat:new:result"},
                f"{name} while waiting for {kind}: {event.get('error')}")
        last = last[-8:] + [name]
    raise RuntimeError(f"waiting for {kind}, received {last}")


def prepare_chat(host, control, stack, index):
    project = host.profile / f"workspace-{index}"
    project.mkdir()
    (project / FILENAME).write_bytes("".join(fixture(index)).encode())
    send(control, "chat:session:new", request_id=f"new-{index}")
    event = receive(control, "chat:session")
    sid = event["navigation"]["effective_id"]
    require(event["session"]["id"] == sid, "wrong session created")
    send(control, "chat:project:set", chat_id=sid, root=str(project), request_id=f"set-{index}")
    binding = receive(control, "chat:project:result", request_id=f"set-{index}")
    require(binding["ok"] and binding["chat_id"] == sid, "workspace binding failed")
    return sid, host.socket(stack, sid)


def play(barrier, sid, ws, turn):
    barrier.wait(timeout=10)
    start = turn.submitted = perf_counter()
    send(ws, "chat", session_id=sid, client_id=turn.tag, ticket_id=turn.tag,
         request_id=turn.tag, text=f"Run offline check {turn.tag}")
    admission = receive(ws, "start", session_id=sid, ticket_id=turn.tag)
    admitted_ms = milliseconds(start)
    run = admission["run_id"]
    turn.run = run
    done = receive(ws, "done", session_id=sid, run_id=run)
    reply_ms = milliseconds(start)
    require(done["status"] == "ok" and done["durable"] and done["text"] == turn.answer,
            f"{turn.tag} unexpected completion {done.get('status')}")
    settled = receive(ws, "run:settled", session_id=sid, run_id=run)
    end = turn.settled = perf_counter()
    receipt = settled.get("receipt") or done["receipt"]
    require(settled["status"] == "ok" and receipt["settled"] and receipt["run_id"] == run
            and receipt["tool_calls"] == 1 and receipt["llm_calls"] == 2, "unexpected receipt")
    require(turn.received and turn.pid, "missing tool execution")
    return {"admission_ms": admitted_ms, "tool_roundtrip_ms": milliseconds(turn.issued, turn.received),
            "done_ms": reply_ms, "settled_ms": milliseconds(start, end),
            "tool_result_bytes": turn.result_bytes}


def verify(host, control, chats, phase):
    model = host.model
    model.check()
    phases = PHASES[:PHASES.index(phase) + 1]
    count = len(phases)
    require(model.calls == 2 * len(chats) * count, "unexpected model request count")
    send(control, "kernel:inventory:get", request_id=phase)
    rows = receive(control, "kernel:inventory:result", request_id=phase)["items"]
    require(len(rows) == len(chats), "unexpected kernel count")
    workers = {}
    executions = set()
    for index, (sid, ws) in enumerate(chats):
        row, = [item for item in rows if item["chat_id"] == sid]
        pid = row["resources"]["process"]["pid"]
        turns = [model.turns[index, name] for name in phases]
        require(all(t.pid == pid for t in turns) and row["generation"] >= 1 and not row["busy"],
                "worker state changed or still busy")
        workers[sid] = (pid, row["generation"])
        send(ws, "kernel:get", request_id=phase, limit=8)
        snapshot = receive(ws, "kernel:snapshot", request_id=phase)
        status = snapshot["status"]
        require(snapshot["runtime_chat_id"] == sid and status["pid"] == pid
                and status["generation"] == row["generation"], "inventory and session disagree")
        profile = status["runtime_profile"]
        require(profile["profile_id"] == "core.v1" and profile["digest"], "unexpected CPython profile")
        host.profiles.add(profile["digest"])
        history = snapshot["history"]
        executions.update(r["execution_id"] for r in history)
        require(len({r["execution_id"] for r in history}) == len(history) == len(turns)
                and all(r["status"] == "ok" and r["run_id"] == t.run and r["outer_tool_call_id"] == t.call
                        and (t.execution is None or t.execution == r["execution_id"])
                        for r, t in zip(history, turns)), "missing or repeated kernel cell")
        effects = host.profile / f"workspace-{index}" / "effects"
        require(effects.read_text("ascii").splitlines() == list(phases), "duplicate or missing effect")
    require(len(executions) == len(chats) * count, "duplicate cross-chat execution")
    pids = {pid for pid, _ in workers.values()}
    require(len(pids) == len(chats), "chat workers shared")
    return workers, host.sample(pids)


def evidence(host, chats):
    model = host.model
    require(model.calls == 4 * chats, "late model request")
    require(len(host.profiles) == 1, "worker profile drift")
    turns = list(model.turns.values())
    require(len({t.run for t in turns}) == 2 * chats, "duplicate run identity")
    return {"model_requests": model.calls, "structured_reads": len(turns),
            "structured_results_sha256": digest("\n".join(t.observed for t in turns)),
            "runtime_profile_digest": next(iter(host.profiles)),
            "tool_projections": sorted({t.projection for t in turns}),
            "workers": len(host.workers), "survivors": sum(map(living, host.children))}


def trial(chats, rust):
    with TemporaryDirectory(prefix="variant1-host-bench-") as temp, scripted_model(chats) as model:
        host = Host(Path(temp).resolve(), model, rust)
        try:
            timing = {"startup_ms": host.ready(), "startup_rss_bytes": host.sample()}
            with ExitStack() as stack, ThreadPoolExecutor(max_workers=chats) as pool:
                start = perf_counter()
                control = host.socket(stack)
                sockets = [prepare_chat(host, control, stack, i) for i in range(chats)]
                timing["setup_ms"] = milliseconds(start)
                previous = None
                for phase in PHASES:
                    release = Barrier(chats + 1)
                    futures = [pool.submit(play, release, sid, ws, model.turns[i, phase])
                               for i, (sid, ws) in enumerate(sockets)]
                    release.wait(timeout=10)
                    turns = [f.result(timeout=TIMEOUT * 3) for f in futures]
                    batch = [model.turns[i, phase] for i in range(chats)]
                    first = min(t.submitted for t in batch)
                    wall = milliseconds(first, max(t.settled for t in batch))
                    skew = milliseconds(first, max(t.submitted for t in batch))
                    workers, memory = verify(host, control, sockets, phase)
                    require(not previous or previous == workers, "warm continuation lost generation")
                    previous = workers
                    timing[phase] = {"batch_ms": wall, "submit_spread_ms": skew,
                                     "turns": turns, "rss_bytes": memory}
            timing["quit_ms"] = host.shutdown()
            timing["verified"] = evidence(host, chats)
            return timing
        finally:
            host.close()


def summary(samples):
    metrics = {}
    for sample in samples:
        for name in ("startup_ms", "setup_ms", "quit_ms"):
            metrics.setdefault(name, []).append(sample[name])
        for name, rss in (sample["startup_rss_bytes"] or {}).items():
            metrics.setdefault("startup_" + name + "_rss_bytes", []).append(rss)
        for phase in PHASES:
            for name in ("batch_ms", "submit_spread_ms"):
                metrics.setdefault(phase + "_" + name, []).append(sample[phase][name])
            for turn in sample[phase]["turns"]:
                for name, time in turn.items():
                    metrics.setdefault(phase + "_" + name, []).append(time)
            for name, rss in (sample[phase]["rss_bytes"] or {}).items():
                metrics.setdefault(phase + "_" + name + "_rss_bytes", []).append(rss)
    return {name: {"n": len(values), "median": round(median(values), 3),
                   "p95": sorted(values)[math.ceil(len(values) * 0.95) - 1]}
            for name, values in metrics.items()}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rust-host", type=Path, default=os.getenv("VARIANT1_RUST_HOST"))
    parser.add_argument("--chats", type=int, nargs="+", choices=range(1, 9), default=[1])
    parser.add_argument("--rounds", type=int, choices=range(1, 21), default=2)
    args = parser.parse_args()
    rust = args.rust_host
    require(rust and rust.is_absolute() and rust.is_file(), "provide an absolute --rust-host executable")
    require(len(set(args.chats)) == len(args.chats), "duplicate chat count")
    with rust.open("rb") as stream:
        build = file_digest(stream, "sha256").hexdigest()
    report = {"schema": "variant1.offline-host-benchmark.v1", "rust_host_sha256": build,
              "benchmark_sha256": sha256(Path(__file__).read_bytes()).hexdigest(),
              "platform": platform.platform(), "python": platform.python_version(),
              "model": MODEL, "profile": "core.v1", "rounds": args.rounds, "samples": [], "summary": []}
    for width, chats in enumerate(args.chats):
        for run in range(args.rounds):
            order = ("python", "rust") if (run + width) % 2 == 0 else ("rust", "python")
            for mode in order:
                print(f"round {run + 1}, {chats} chats, {mode}", file=sys.stderr, flush=True)
                sample = trial(chats, rust if mode == "rust" else None)
                report["samples"].append({"mode": mode, "chats": chats, "round": run + 1, **sample})
            pair = report["samples"][-2:]
            for field in ("structured_results_sha256", "runtime_profile_digest"):
                require(pair[0]["verified"][field] == pair[1]["verified"][field],
                        f"Python / Rust mismatch: {field}")
        for mode in ("python", "rust"):
            group = [s for s in report["samples"] if (s["mode"], s["chats"]) == (mode, chats)]
            report["summary"].append({"mode": mode, "chats": chats, "metrics": summary(group)})
    with rust.open("rb") as stream:
        require(build == file_digest(stream, "sha256").hexdigest(), "host binary changed during run")
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()

r"""Opt-in source-host measurements on synthetic profiles and a loopback provider.

    worker/.venv/bin/python -IB scripts/tests/benchmark-host.py \
      --host "$PWD/target/release/variant1-host" --host-sha256 "$PIN" \
      --build release --samples 5 --out /absolute/private/fresh-report.json

Run after building the host and installing checkout test dependencies. Cold
means a fresh profile. Warm reopens that same one-chat profile in a new host.
Neither run flushes OS caches. Readiness ends at a usable authenticated chat,
excluding the desktop UI. Request time is measured at the fake provider after
parsing the first prompt. The first token arrives at the WebSocket client.
The next prompt requests a real local cell. Its completion is the successful
tool result, confirmed against the provider's observation and worker inventory.

Warm capacity grows from one to five to ten chats, each with one resident
kernel. Peak is the largest sampled sum of host and descendant RSS during
each growth step, including settling and idle. RSS can double-count shared
pages. Settled RSS is the median idle sample. CPU is idle user + system time
as a percentage of one core. The harness and loopback server stay outside
the measured family. --quick exercises just one pair and one chat.
"""

import argparse
from contextlib import contextmanager
from hashlib import file_digest
import json
import math
import os
from pathlib import Path
import platform
from statistics import median
import sys
import tempfile
import threading
from time import perf_counter, sleep
from typing import NamedTuple

import psutil


ROOT = Path(__file__).resolve().parents[2]
POLL = .002
INTERVAL = .05
CELL = {"code": "import os, sys; print(sys.implementation.name, os.getpid(), 6 * 7)"}


def digest(path):
    with path.open("rb") as source:
        return file_digest(source, "sha256").hexdigest()


class Point(NamedTuple):
    at: float
    owners: frozenset
    rss: int
    cpu: float


def snapshot(root):
    owners = set()
    rss = cpu = 0
    for proc in [root, *root.children(recursive=True)]:
        try:
            with proc.oneshot():
                usage = proc.cpu_times()
                size = proc.memory_info().rss
                identity = (proc.pid, proc.create_time())
            if not proc.is_running():
                raise psutil.NoSuchProcess(proc.pid)
        except psutil.NoSuchProcess:
            if proc is root:
                raise
            continue
        owners.add(identity)
        cpu += usage.user + usage.system
        rss += size
    return Point(perf_counter(), frozenset(owners), rss, cpu)


@contextmanager
def sample_family(root):
    samples = [snapshot(root)]
    stop = threading.Event()
    failures = []

    def collect():
        try:
            while not stop.wait(INTERVAL):
                samples.append(snapshot(root))
        except Exception as exc:
            failures.append(exc)

    thread = threading.Thread(target=collect)
    thread.start()
    try:
        yield samples
    finally:
        stop.set()
        thread.join()
    if failures:
        raise failures[0]
    samples.append(snapshot(root))


def memory_stats(samples, idle_start, worker_ids):
    idle = [point for point in samples if point.at >= idle_start]
    assert len(idle) >= 2
    first, last = idle[0], idle[-1]
    assert all(point.owners == first.owners for point in idle), "family changed during idle"
    assert worker_ids <= {pid for pid, _ in first.owners}, "worker left the measured family"
    duration = last.at - first.at
    assert duration > 0 and last.cpu >= first.cpu
    return {
        "idle_cpu_pct_one_core": round(100 * (last.cpu - first.cpu) / duration, 3),
        "idle_seconds": round(duration, 3),
        "process_count": len(first.owners),
        "samples": len(samples),
        "peak_rss_bytes": max(point.rss for point in samples),
        "settled_rss_bytes": int(median(point.rss for point in idle)),
    }


def milliseconds(start, end):
    return round(1000 * (end - start), 3)


def turn(api, ws, provider, chat, ticket, *, cell):
    arrivals = []

    def request(_user):
        arrivals.append(perf_counter())
        return CELL if cell else None

    provider.tool = request
    submitted = perf_counter()
    api.submit(ws, chat, ticket, "calculate" if cell else "hello")
    run = api.frame(ws, "start", session_id=chat, ticket_id=ticket)["run_id"]
    if cell:
        tool = api.frame(ws, "activity", event="tool:start", run_id=run, tool="ipython")
        tool_started = perf_counter()
        api.frame(ws, "activity", event="tool:result", call_id=tool["call_id"], status="ok")
        completed = perf_counter()
    token = api.frame(ws, "token", run_id=run)
    received = perf_counter()
    reply = api.frame(ws, "done", run_id=run, durable=True, status="ok")
    api.frame(ws, "run:settled", run_id=run)
    assert token["token"] == reply["text"] and reply["text"]
    if not cell:
        assert len(arrivals) == 1 and submitted <= arrivals[0] <= received
        return {"submit_to_request_ms": milliseconds(submitted, arrivals[0]),
                "submit_to_token_ms": milliseconds(submitted, received),
                "request_to_token_ms": milliseconds(arrivals[0], received)}
    assert len(arrivals) == 2
    result = api.worker_reply(provider)
    runtime, pid, answer = result["text"].split()
    assert result["status"] == "ok" and runtime == "cpython" and answer == "42"
    return int(pid), {"submit_to_cell_ms": milliseconds(submitted, completed),
                      "tool_start_to_result_ms": milliseconds(tool_started, completed)}


def run_host(api, profile, provider, previous, quick):
    phase = "warm" if previous else "cold"
    timings, resources, kernels = {}, {}, {}
    with api.running(profile, mode="native", poll_interval=POLL) as host:
        root = psutil.Process(host.proc.pid)
        with host.ws() as ws:
            first = api.native_session(ws)
            timings["launch_to_chat_ms"] = milliseconds(host.started, perf_counter())
            assert first and (not previous or first == previous)
            for count in ([1] if quick or not previous else [1, 5, 10]):
                with sample_family(root) as samples:
                    while len(kernels) < count:
                        ticket = f"{phase}-{len(kernels)}"
                        if not kernels:
                            chat = first
                            timings.update(turn(api, ws, provider, chat, ticket + "-greet", cell=False))
                        else:
                            ws.send(json.dumps({"type": "chat:session:new", "request_id": ticket + "-new"}))
                            chat = api.frame(ws, "chat:session")["navigation"]["effective_id"]
                        assert chat not in kernels
                        pid, cell_times = turn(api, ws, provider, chat, ticket, cell=True)
                        if not kernels:
                            timings.update(cell_times)
                        api.check_source_worker(host, psutil.Process(pid))
                        assert pid not in kernels.values()
                        kernels[chat] = pid
                    assert {row["chat_id"]: row["pid"] for row in api.inventory(ws)} == kernels
                    sleep(.2 if quick else 1)
                    idle_start = perf_counter()
                    sleep(.4 if quick else 2)
                resources[str(count)] = memory_stats(samples, idle_start, set(kernels.values()))
                assert {row["chat_id"]: row["pid"] for row in api.inventory(ws)} == kernels
        children = root.children(recursive=True)
        host.shutdown()
        _, remaining = psutil.wait_procs(children, timeout=5)
        assert not root.is_running() and not remaining, "fixture process remained after shutdown"
    return first, {"timings": timings, "chats": resources}


def distribution(values):
    ordered = sorted(values)
    return {"min": ordered[0], "median": median(ordered),
            "p95": ordered[math.ceil(.95 * len(ordered)) - 1], "max": ordered[-1]}


def summarize(rows):
    result = {}
    for key, example in rows[0].items():
        values = [row[key] for row in rows]
        result[key] = summarize(values) if isinstance(example, dict) else distribution(values)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--host", type=Path, required=True)
    parser.add_argument("--host-sha256", required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--build", choices=["debug", "release", "other"], default="other")
    parser.add_argument("--samples", type=int, default=5)
    parser.add_argument("--quick", action="store_true")
    args = parser.parse_args()
    if not sys.flags.isolated or not __debug__:
        parser.error("run with -IB and assertions enabled")
    if not 1 <= args.samples <= 100:
        parser.error("choose a sample count from 1 to 100")
    if not (args.host.is_absolute() and args.host.is_file() and not args.host.is_symlink()
            and os.access(args.host, os.X_OK) and digest(args.host) == args.host_sha256):
        parser.error("supply an absolute executable host path and its matching SHA-256")
    if not args.out.is_absolute() or not args.out.parent.is_dir() or os.path.lexists(args.out):
        parser.error("use a new absolute report path in an existing private directory")
    os.environ["VARIANT1_RUST_HOST"] = str(args.host)
    os.environ["NO_PROXY"] = os.environ["no_proxy"] = "127.0.0.1,localhost"
    sys.path.insert(0, str(ROOT / "worker"))
    from tests.host import test_host as api
    from worker_bundle import source_identity

    worker = source_identity(ROOT / "worker")
    config = digest(ROOT / "config/llm_config.default.json")
    samples = []
    for _ in range(1 if args.quick else args.samples):
        with tempfile.TemporaryDirectory(prefix="variant1-host-bench-") as directory:
            profile = Path(directory).resolve()
            with api.loopback_provider(profile) as provider:
                chat, cold = run_host(api, profile, provider, None, args.quick)
                _, warm = run_host(api, profile, provider, chat, args.quick)
                samples.append({"cold": cold, "warm": warm})
    assert digest(args.host) == args.host_sha256
    assert worker == source_identity(ROOT / "worker")
    assert config == digest(ROOT / "config/llm_config.default.json")
    report = {
        "schema": "variant1.source-host-benchmark.v1",
        "host_sha256": args.host_sha256,
        "worker": worker,
        "base_config_sha256": config,
        "system": {"os": platform.system(), "release": platform.release(),
                   "machine": platform.machine(), "logical_cpus": psutil.cpu_count(),
                   "physical_cpus": psutil.cpu_count(logical=False), "ram_bytes": psutil.virtual_memory().total,
                   "python": platform.python_version(), "psutil": psutil.__version__},
        "settings": {"quick": args.quick, "provider": "loopback", "mode": "native",
                     "build_label": args.build, "samples": len(samples),
                     "poll_seconds": POLL, "sample_seconds": INTERVAL,
                     "settle_seconds": .2 if args.quick else 1, "idle_seconds": .4 if args.quick else 2},
        "samples": samples,
        "summary": summarize(samples),
    }
    with open(args.out, "x", encoding="utf-8", opener=lambda path, flags: os.open(path, flags, 0o600)) as stream:
        json.dump(report, stream, indent=2)
        stream.write("\n")


if __name__ == "__main__":
    main()

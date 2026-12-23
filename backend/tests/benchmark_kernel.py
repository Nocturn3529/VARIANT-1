"""Opt-in comparison. Run node scripts/test-python.js tests/benchmark_kernel.py -q -s."""

import asyncio
from collections import Counter, defaultdict
import json
import math
import os
import platform
import statistics
from time import perf_counter
from types import SimpleNamespace

import psutil
import pytest

from kernel_runtime.contracts import KernelLimits
from kernel_runtime.integration import bind_outer_tool_call_id, register_ipython_tool
from run_context import Variant1RunContext, bind_run_context
from test_kernel_runtime import create_kernel_stack


SELECTOR = "VARIANT1_RUST_KERNEL_SUPERVISOR"
WARM_PAIRS = 5


def _elapsed(start):
    return round((perf_counter() - start) * 1000, 3)


def _cpu_ms(process):
    times = process.cpu_times()
    return (times.user + times.system) * 1000


async def _scripted_chat(tool, chat, project, ready, samples):
    project.mkdir()
    context = Variant1RunContext.create(
        source="test", run_id=f"run-{chat}",
        metadata={"chat_id": chat, "working_directory": str(project)},
    )
    generation = None
    executions = 0
    last_sequence = 0

    async def cell(phase, code, expected):
        nonlocal generation, executions, last_sequence
        with bind_run_context(context), bind_outer_tool_call_id(f"{chat}-{executions}"):
            start = perf_counter()
            reply = await tool.run({"code": code})
            samples[phase].append(_elapsed(start))
        result = reply.programmatic_value
        assert result["status"] == "ok" and result["text"].strip() == expected
        if generation is None:
            samples["ready_ms"].append(round((ready[chat] - start) * 1000, 3))
            generation = result["kernel_generation"]
        executions += 1
        assert result["kernel_generation"] == generation
        assert result["execution_count"] == executions
        assert result["ledger"]["sequence"] > last_sequence
        last_sequence = result["ledger"]["sequence"]

    with bind_run_context(context):
        await tool.run({"category": "build"})
    assert chat not in ready
    await cell("first_ms", (
        "import asyncio, os\n"
        f"assert os.path.samefile(os.getcwd(), {str(project)!r})\n"
        f"assert {SELECTOR!r} not in os.environ\n"
        f"owner = {chat!r}\nn = 0\nprint(owner)"
    ), chat)
    for n in range(1, WARM_PAIRS + 1):
        expected = f"{chat}-{n}"
        await cell("warm_ms", "await asyncio.sleep(0)\nn += 1\nprint(f'{owner}-{n}')", expected)
        await cell("nested_ms", "print(tools.read_file(path=f'{owner}-{n}'))", expected)


async def _trial(root, count, supervisor):
    root.mkdir()
    samples = defaultdict(list)
    ready, calls, retries = {}, Counter(), []
    manager, runtimes, _ = create_kernel_stack(root, limits=KernelLimits())
    original_emit = manager.emit

    def observe(event, **fields):
        if event == "kernel:ready":
            ready[fields["chat_id"]] = perf_counter()
        elif event == "kernel:boot_retry":
            retries.append(fields["chat_id"])
        original_emit(event, **fields)

    async def echo(args):
        calls[args["path"]] += 1
        return args["path"]

    processes = []
    try:
        manager.emit = observe
        registry = manager.broker.registry
        registry.get("read_file").handler = echo
        runtime = SimpleNamespace(session_runtimes=runtimes, catalog=manager.catalog_service, kernel=manager)
        register_ipython_tool(registry, lambda: runtime)
        tool = registry.get("ipython")
        chats = [f"chat-{index}" for index in range(count)]
        for chat in chats:
            runtimes.ensure_runtime(chat, is_new=True)
        host = psutil.Process()
        cpu_start = _cpu_ms(host)
        start = perf_counter()
        async with asyncio.timeout(120), asyncio.TaskGroup() as tasks:
            for chat in chats:
                tasks.create_task(_scripted_chat(tool, chat, root / chat, ready, samples))
        elapsed = perf_counter() - start
        samples["host_cpu_ms"].append(round(_cpu_ms(host) - cpu_start, 3))
        samples["cells_per_second"].append(round(count * (1 + 2 * WARM_PAIRS) / elapsed, 2))
        assert not retries
        assert calls == Counter(f"{chat}-{n}" for chat in chats for n in range(1, WARM_PAIRS + 1))
        samples["host_rss_bytes"].append(host.memory_info().rss)
        for chat in chats:
            state = manager.status(chat)
            resources = state["resources"]
            assert resources["measurement_source"] == "live_interpreter"
            worker = psutil.Process(resources["process"]["pid"])
            processes.append(worker)
            samples["worker_rss_bytes"].append(worker.memory_info().rss)
            samples["worker_cpu_ms"].append(round(_cpu_ms(worker), 3))
            if supervisor is not None:
                parent = psutil.Process(state["supervisor_pid"])
                processes.append(parent)
                assert state["pid"] == worker.pid and os.path.samefile(parent.exe(), supervisor)
                assert parent in worker.parents()
                samples["supervisor_rss_bytes"].append(parent.memory_info().rss)
                samples["supervisor_cpu_ms"].append(round(_cpu_ms(parent), 3))
            else:
                assert "supervisor_pid" not in state
        assert len(set(processes)) == len(processes)
    finally:
        start = perf_counter()
        shutdown = await manager.shutdown()
        samples["shutdown_ms"].append(_elapsed(start))
    assert shutdown["ok"], shutdown
    assert not [p.pid for p in processes if p.is_running()]
    return samples


@pytest.mark.parametrize("chats", [1, 4, 8])
async def test_kernel_benchmark(tmp_path, monkeypatch, chats):
    rounds = int(os.environ.get("VARIANT1_BENCHMARK_ROUNDS", "4"))
    assert rounds > 0
    variants = {"python": None}
    if SELECTOR in os.environ:
        variants["rust"] = os.environ[SELECTOR]
    stats = {mode: defaultdict(list) for mode in variants}
    for trial in range(rounds):
        for mode in (reversed(variants) if trial % 2 else variants):
            with monkeypatch.context() as env:
                if mode == "python":
                    env.delenv(SELECTOR, raising=False)
                samples = await _trial(tmp_path / f"{trial}-{mode}", chats, variants[mode])
            print("KERNEL_SAMPLE", json.dumps(dict(trial=trial, mode=mode, chats=chats, samples=samples)))
            for key, values in samples.items():
                stats[mode][key].extend(values)
    for mode, measurements in stats.items():
        summary = {
            key: dict(n=len(values), median=round(statistics.median(values), 3),
                      p95=sorted(values)[math.ceil(0.95 * len(values)) - 1])
            for key, values in measurements.items()
        }
        print("KERNEL_SUMMARY", json.dumps(dict(
            mode=mode, chats=chats, rounds=rounds, platform=platform.platform(),
            python=platform.python_version(), packaged_worker=bool(os.getenv("VARIANT1_TEST_KERNEL_EXE")),
            metrics=summary,
        )))

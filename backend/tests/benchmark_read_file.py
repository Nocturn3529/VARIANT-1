"""Run with node scripts/test-python.js tests/benchmark_read_file.py -q -s."""

from collections import defaultdict
import hashlib
import json
import math
import os
import platform
import statistics
from time import perf_counter
from types import SimpleNamespace

import psutil

import builtin_tools
from kernel_runtime.contracts import KernelLimits
from kernel_runtime.integration import bind_outer_tool_call_id, register_ipython_tool
from run_context import Variant1RunContext, bind_run_context
from rust_host_services import SELECTOR, selected_library
from test_kernel_runtime import create_kernel_stack


def _workload(root):
    fixtures = {
        "small": ("hello 🐚\r\n".encode() * 16, ""),
        "multipart": (b'"\\payload\\n' * 75_000, ""),
        "artifact": (b"file content\n" * 90_000, ""),
        "tail": (b"0123456789abcdef\r\n" * 900_000 + b"end\xff\n", ", offset=900001, limit=1"),
    }
    cases = {}
    for name, (raw, options) in fixtures.items():
        path = root / f"{name}.txt"
        path.write_bytes(raw)
        code = f"value = tools.read_file(path={str(path)!r}{options})\n"
        if name == "artifact":
            code += "assert value.text is None and value.artifact_ref\nprint(value.full_sha256)"
        elif name == "tail":
            code += (
                "assert value.text == 'end�\\n' and value.next_offset is None\n"
                "assert value.total_lines == 900001\nprint(value.source_sha256)"
            )
        else:
            code += "print(hashlib.sha256(value.encode()).hexdigest())"
        cases[name] = code, hashlib.sha256(raw).hexdigest(), len(raw)
    return cases


async def test_real_read_file(tmp_path):
    rounds = int(os.environ.get("VARIANT1_BENCHMARK_ROUNDS", "6"))
    assert rounds > 0
    native = selected_library() is not None
    assert native == (SELECTOR in os.environ)
    cases = _workload(tmp_path)
    manager, runtimes, _ = create_kernel_stack(tmp_path, limits=KernelLimits())
    chat = "read-benchmark"
    samples = defaultdict(list)
    calls = []
    processes = []

    async def read(args):
        started = perf_counter()
        result = await builtin_tools.read_file(args)
        calls.append((args["path"], perf_counter() - started, result.receipt_metadata))
        return result

    try:
        registry = manager.broker.registry
        reader = registry.get("read_file")
        reader.handler = read
        reader.params = next(row[3] for row in builtin_tools._defs() if row[0] == "read_file")
        reader.schema_revision = "variant1.read-file.v2"
        manager.catalog_service.reconcile_registry()
        runtime = SimpleNamespace(session_runtimes=runtimes, catalog=manager.catalog_service, kernel=manager)
        register_ipython_tool(registry, lambda: runtime)
        ipython = registry.get("ipython")
        runtimes.ensure_runtime(chat, is_new=True)
        context = Variant1RunContext.create(
            source="test", run_id="read-bench", metadata={"chat_id": chat, "working_directory": str(tmp_path)},
        )
        with bind_run_context(context):
            await ipython.run({"category": "build"})
            with bind_outer_tool_call_id("warmup"):
                first = await ipython.run({"code": f"import hashlib, os\nassert {SELECTOR!r} not in os.environ"})
            assert first.programmatic_value["status"] == "ok"
            generation = first.programmatic_value["kernel_generation"]
            state = manager.status(chat)
            assert (manager._leases[chat].bridge._native is not None) == native
            processes.extend(psutil.Process(state[k]) for k in ("pid", "supervisor_pid") if k in state)
            assert ("supervisor_pid" in state) == bool(manager.kernel_supervisor)
            for trial in range(rounds + 1):
                for name in (reversed(cases) if trial % 2 else cases):
                    code, digest, size = cases[name]
                    count = len(calls)
                    with bind_outer_tool_call_id(f"read-{trial}-{name}"):
                        start = perf_counter()
                        reply = await ipython.run({"code": code})
                        elapsed = perf_counter() - start
                    result = reply.programmatic_value
                    assert result["status"] == "ok" and result["text"].strip() == digest, result
                    assert result["kernel_generation"] == generation and result["execution_count"] == count + 2
                    assert len(calls) == count + 1
                    path, handler, metadata = calls[-1]
                    assert path == str(tmp_path / f"{name}.txt")
                    assert metadata["source_sha256"] == digest
                    if trial:
                        samples[name].append(dict(
                            handler_ms=round(handler * 1000, 3), cell_ms=round(elapsed * 1000, 3),
                        ))
    finally:
        shutdown = await manager.shutdown()
    assert shutdown["ok"] and not any(p.is_running() for p in processes)
    for case, rows in samples.items():
        summary = {}
        for metric in ("handler_ms", "cell_ms"):
            values = sorted(row[metric] for row in rows)
            summary[metric] = dict(median=statistics.median(values), p95=values[math.ceil(rounds * .95) - 1])
        print("READ_SAMPLE", json.dumps(dict(
            host="rust" if native else "python", supervised=bool(manager.kernel_supervisor),
            case=case, bytes=cases[case][2], rounds=rounds, samples=rows, summary=summary,
            platform=platform.platform(), python=platform.python_version(),
        )))

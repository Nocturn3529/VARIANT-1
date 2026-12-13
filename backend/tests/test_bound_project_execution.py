"""Project bindings and terminal launch identity across host calls."""

import asyncio
from dataclasses import replace
import json
import os
from pathlib import Path
import sys
from types import SimpleNamespace

import pytest

import builtin_tools
from execution_hosts.profiles import ExecutionProfileRegistry
from file_paths import effective_path
from kernel_runtime.integration import bind_outer_tool_call_id, register_ipython_tool
from project_context import ProjectBindingError, host_project_context
from run_context import Variant1RunContext, bind_run_context
import shell_tool
from test_kernel_runtime import kernel_stack  # noqa: F401
from test_shell_tool import (
    _kernel_context,
    _kernel_host,
    execution_runtime,  # noqa: F401
    shell_tool_deps,  # noqa: F401
    workspace,  # noqa: F401
)
from tools import ToolError
from work_fabric.scope import WorkScope


@pytest.mark.parametrize("name", ["project ", "project\n", "$TESTNAME"])
async def test_absolute_process_cwd_is_literal_in_receipt_and_subprocess(
    tmp_path, monkeypatch, execution_runtime, name,
):
    if os.name == "nt" and name.endswith((" ", "\n")):
        pytest.skip("Win32 paths do not support this spelling")
    monkeypatch.setenv("TESTNAME", "project")
    selected = tmp_path / name
    for root, contents in ((selected, "selected"), (tmp_path / "project", "sibling")):
        root.mkdir()
        (root / "marker.txt").write_text(contents)
    monkeypatch.setenv("VARIANT1_PROJECT_ROOT", str(selected))
    assert host_project_context(SimpleNamespace()).cwd == str(selected.resolve())
    _, broker = _kernel_host(execution_runtime)
    context = _kernel_context()
    run = Variant1RunContext.create(
        source="chat", metadata={"working_directory": str(selected)},
    )
    with bind_run_context(run):
        for index, options in enumerate(({}, {"cwd": str(selected)})):
            receipt = await broker.invoke_name("run_command", {
                "argv": [
                    sys.executable, "-c",
                    "import os, json; print(json.dumps([os.getcwd(), open('marker.txt').read()]))",
                ],
                **options,
            }, replace(context, nested_call_id=f"literal-{index}"))
            assert receipt.ok, receipt.to_dict()
            result = receipt.result_value
            actual, marker = json.loads(result["stdout"])
            assert Path(actual) == Path(result["cwd"]) == selected.resolve()
            assert marker == "selected"


async def test_removed_run_binding_never_falls_back_to_home_or_process_cwd(
    workspace, execution_runtime, tmp_path, monkeypatch,
):
    fallback = tmp_path / "fallback"
    fallback.mkdir()
    monkeypatch.chdir(fallback)
    monkeypatch.setenv("HOME", str(fallback))
    moved = workspace.rename(tmp_path / "moved")
    for cwd in (None, "."):
        with pytest.raises(ToolError, match="bound project is unavailable"):
            await shell_tool.run_command({
                "argv": [sys.executable, "-c", "open('unexpected', 'w').close()"],
                **({"cwd": cwd} if cwd else {}),
            })
    with pytest.raises(ProjectBindingError, match="bound project is unavailable"):
        await builtin_tools.apply_patch({"path": "unexpected", "content": "wrong"})
    assert not (fallback / "unexpected").exists()
    assert effective_path(str(moved / "hello.txt")) == str((moved / "hello.txt").resolve())
    explicit = await shell_tool.run_command({
        "argv": [sys.executable, "-c", "print(open('hello.txt').read())"],
        "cwd": str(moved),
    })
    assert "--- stdout ---\nhi" in explicit
    moved.rename(workspace)
    assert effective_path("hello.txt") == str((workspace / "hello.txt").resolve())


async def test_live_kernel_and_host_tools_share_the_pinned_project_until_revision(
    kernel_stack, tmp_path,
):
    manager, runtimes, _ = kernel_stack
    projects = [tmp_path / "one", tmp_path / "two"]
    for root in projects:
        root.mkdir()
        (root / "marker.txt").write_text(root.name)
    runtime = SimpleNamespace(
        session_runtimes=runtimes, catalog=manager.catalog_service, kernel=manager,
    )
    registry = manager.broker.registry
    registry.get("read_file").handler = builtin_tools.read_file
    register_ipython_tool(registry, lambda: runtime)
    tool = registry.get("ipython")
    chat = "bound-project"
    notes = []

    async def execute(root, code, *, revision=0):
        context = Variant1RunContext.create(
            source="chat",
            work_scope=WorkScope(chat_id=chat, workspace_revision=revision),
            metadata={"chat_id": chat, "working_directory": str(root)},
        )
        with bind_run_context(context), bind_outer_tool_call_id(context.run_id):
            notes.append(manager.continuation_context(chat))
            result = await tool.run({"category": "build", "code": code})
            assert context.metadata["working_directory"] == str(root)
            assert effective_path("marker.txt") == str((root / "marker.txt").resolve())
            return result

    read = (
        "from pathlib import Path\n"
        "print('fresh', Path('marker.txt').read_text())\n"
        "print('host', tools.read_file(path='marker.txt'))\n"
        "print('async host', await tools.read_file.async_(path='marker.txt'))"
    )
    try:
        first = await execute(projects[0],
            "import asyncio\n"
            "from pathlib import Path\n"
            "saved = Path('marker.txt')\n"
            "gate = asyncio.Event()\n"
            "async def retained():\n"
            "    await gate.wait()\n"
            "    return saved.read_text()\n"
            "task = asyncio.create_task(retained())\n" + read,
        )
        switched = await execute(projects[1],
            "gate.set()\n"
            "print('saved', saved.read_text(), 'task', await task)\n" + read,
        )
        assert "fresh one" in str(first) and "host one" in str(first)
        assert "async host one" in str(first)
        assert "saved one task one" in str(switched)
        assert "fresh one" in str(switched) and "\nhost one" in str(switched)
        assert "async host one" in str(switched)
        assert "restart the kernel" in notes[1]
        assert all(repr(str(project.resolve())) in notes[1] for project in projects)
        assert first.receipt_metadata["kernel_generation"] == switched.receipt_metadata["kernel_generation"]
        assert "restart the kernel" in str(switched)
        assert switched.receipt_metadata["workspace_binding"] == {
            "pinned": str(projects[0].resolve()), "requested": str(projects[1].resolve()),
        }
        revised = await execute(projects[1], read, revision=7)
        assert revised.receipt_metadata["kernel_generation"] > switched.receipt_metadata["kernel_generation"]
        assert "fresh two" in str(revised) and "\nhost two" in str(revised)
        assert "async host two" in str(revised)
        assert "workspace_binding" not in revised.receipt_metadata
        assert "[Kernel workspace]" not in notes[2]
    finally:
        await manager.shutdown()


def _terminal_fixture(execution_runtime, workspace):
    execution_runtime.terminals.profiles = ExecutionProfileRegistry({
        "marker": [sys.executable, "-u", "-c",
            "import sys\n"
            "for line in sys.stdin:\n"
            "    with open('marker.txt', 'a') as handle: handle.write(line.strip())\n"
            "    print('processed', flush=True)"],
    })
    _, broker = _kernel_host(execution_runtime)

    async def invoke(index, command="x"):
        context = replace(
            _kernel_context(), cell_execution_id=f"cell-{index}",
            outer_tool_call_id=f"outer-{index}", nested_call_id=f"nested-{index}",
        )
        return await broker.invoke_name("run_command", {
            "mode": "terminal", "profile": "marker", "force_pipe_fallback": True,
            "cwd": str(workspace), "command": command, "idempotency_key": "start-once",
        }, context)

    return invoke


async def test_terminal_startup_reuses_one_receipt_across_cells(workspace, execution_runtime):
    invoke = _terminal_fixture(execution_runtime, workspace)
    first = await invoke(1)
    assert first.ok, first.to_dict()
    handle = first.result_value["$variant1_handle"]
    terminal_id = handle["id"]
    receipt = handle["metadata"]["initial_input"]
    marker = workspace / "marker.txt"
    async with asyncio.timeout(10):
        while not marker.exists() or not marker.read_text():
            await asyncio.sleep(0.02)
        while execution_runtime.terminals.repository.terminal_launch(terminal_id)[1]["state"] != "written":
            await asyncio.sleep(0.02)
    # Later ordinary writes must not evict the startup receipt.
    for _ in range(18):
        execution_runtime.terminals.write(terminal_id, "\n")
    second = await invoke(2)
    assert second.ok, second.to_dict()
    retried = second.result_value["$variant1_handle"]
    assert retried["id"] == terminal_id
    assert retried["metadata"]["initial_input"]["write_id"] == receipt["write_id"]
    assert retried["metadata"]["initial_input"]["state"] == "written"
    changed = await invoke(3, command="new")
    assert not changed.ok
    assert "different terminal recipe" in str(changed.to_dict())
    events = execution_runtime.events(entity_kind="terminal", entity_id=terminal_id)
    assert len([event for event in events if event.event_type == "terminal.input_queued"]) == 19
    assert marker.read_text() == "x"


async def test_terminal_startup_does_not_replay_an_uncertain_write(
    workspace, execution_runtime, monkeypatch,
):
    from execution_hosts.pipe_reader import PipeInput

    attempts = []
    def uncertain(_input, raw, *, should_stop=None):
        attempts.append(raw)
        raise OSError("input delivery uncertain")

    monkeypatch.setattr(PipeInput, "write", uncertain)
    invoke = _terminal_fixture(execution_runtime, workspace)
    first = await invoke(1)
    assert first.ok, first.to_dict()
    handle = first.result_value["$variant1_handle"]
    async with asyncio.timeout(10):
        while execution_runtime.terminals.repository.terminal_launch(handle["id"])[1]["state"] != "unknown_effect":
            await asyncio.sleep(0.02)
    second = await invoke(2)
    assert second.ok, second.to_dict()
    receipt = second.result_value["$variant1_handle"]["metadata"]["initial_input"]
    assert receipt["state"] == "unknown_effect" and receipt["written_bytes"] is None
    assert receipt["write_id"] == handle["metadata"]["initial_input"]["write_id"]
    assert len(attempts) == 1

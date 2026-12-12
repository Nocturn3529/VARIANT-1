"""Cross-cell behavior on a real, isolated persistent CPython worker."""

import asyncio
from itertools import count

import pytest

from kernel_runtime.repl_worker import _clean_traceback
from test_kernel_runtime import kernel_stack  # noqa: F401


CHAT = "repl-cells"


@pytest.fixture
async def live(kernel_stack):
    manager, runtimes, _ = kernel_stack
    runtimes.ensure_runtime(CHAT, is_new=True)
    manager.catalog_service.select(CHAT, "build")
    ids = count()

    async def cell(code, **options):
        index = next(ids)
        return await manager.execute(
            chat_id=CHAT, code=code, run_id=f"run-{index}",
            outer_tool_call_id=f"call-{index}", **options,
        )

    try:
        yield manager, cell
    finally:
        await manager.shutdown()


async def test_remount_restores_original_bindings_imports_and_inventory(live):
    manager, cell = live
    start = await cell(
        "import sys, types\n"
        "children = alias = ['Ada', 'Raj']\n"
        "module = sys.modules['children'] = types.ModuleType('children')"
    )
    assert start.ok
    for index in range(2):
        manager.catalog_service.select(CHAT, "operate")
        active = await cell(
            "assert children is not alias\n"
            "import children\n"
            "assert children is not module\n"
            "alias.append('visible through alias')\n"
            "artifacts = ['user data']"
        )
        assert active.ok, active.output.text()
        assert "children" not in active.output.namespace_inventory
        assert "artifacts" in active.output.namespace_inventory
        continuation = manager.continuation_context(CHAT, current_user_text="Use artifacts")
        assert "artifacts" in continuation
        manager.catalog_service.select(CHAT, "build")
        restored = await cell(
            "assert children is alias\n"
            "assert sys.modules['children'] is module\n"
            "assert artifacts != ['user data']\n"
            "len(children)"
        )
        assert restored.ok, restored.to_dict()
        assert restored.output.text().strip() == str(3 + index)
        assert "children" in restored.output.namespace_inventory
        assert "artifacts" not in restored.output.namespace_inventory
        assert restored.generation == active.generation == start.generation
    assert (await cell("children = None")).ok
    manager.catalog_service.select(CHAT, "operate")
    assert (await cell("assert children is not None and artifacts == ['user data']")).ok
    manager.catalog_service.select(CHAT, "build")
    assert (await cell("assert children is None")).ok


async def test_runtime_helpers_repaired_before_and_after_remount(live):
    manager, cell = live
    first = await cell(
        "helpers = display, clear_output, Variant1CapabilityError, Variant1CapabilityFailure"
    )
    assert first.ok
    for category in ("build", "operate", "build"):
        manager.catalog_service.select(CHAT, category)
        changed = await cell(
            "display = 'table'\n"
            "del clear_output, Variant1CapabilityFailure\n"
            "Variant1CapabilityError = None\n"
            "raise ValueError('interrupted before repair')"
        )
        assert changed.status == "error"
        repaired = await cell(
            "assert helpers == (display, clear_output, Variant1CapabilityError, Variant1CapabilityFailure)\n"
            "clear_output()\n"
            "display(42)"
        )
        assert repaired.ok, repaired.to_dict()
        assert repaired.generation == first.generation
        assert "42" in repaired.output.text()


async def test_broken_rich_display_warns_without_repeating_or_failing_evaluation(live):
    _, cell = live
    result = await cell(
        "marker = []\n"
        "class Broken:\n"
        "    def _repr_mimebundle_(self): raise ValueError('bad bundle')\n"
        "    @property\n"
        "    def _repr_html_(self): raise LookupError('bad lookup')\n"
        "    def __repr__(self): return 'plain fallback'\n"
        "marker.append(42)\n"
        "Broken()"
    )
    assert result.ok, result.to_dict()
    output = result.output.text()
    assert "Display warning" in output and "bad bundle" in output and "bad lookup" in output
    assert "plain fallback" in output
    assert not result.output.error_name
    follow = await cell(
        "assert isinstance(_, Broken) and marker == [42]\n"
        "class Good:\n"
        "    def _repr_mimebundle_(self): return {'text/plain': 'already rendered'}, {}\n"
        "    def __repr__(self): marker.append('unexpected repr'); return 'fallback'\n"
        "display(Good())\n"
        "Good()"
    )
    assert follow.ok and follow.generation == result.generation
    assert follow.output.text().count("already rendered") == 2
    assert (await cell("marker")).output.text().strip() == "[42]"


async def test_task_group_leaves_keep_their_earlier_cell_source(live):
    _, cell = live
    definition = await cell(
        "import asyncio\n"
        "async def bad(index):\n"
        "    await asyncio.sleep(0)\n"
        "    raise ValueError(f'bad input at index {index}')"
    )
    failed = await cell(
        "async with asyncio.TaskGroup() as group:\n"
        "    group.create_task(bad(12))\n"
        "    group.create_task(bad(31))"
    )
    assert failed.error_code == "python_exception"
    for text in (failed.model_observation(), failed.output.text()):
        assert "ValueError: bad input at index 12" in text
        assert "ValueError: bad input at index 31" in text
        assert definition.execution_id in text
        assert "raise ValueError(f'bad input" in text
        assert "repl_worker.py" not in text


async def test_cause_chain_respects_explicit_suppression(live):
    _, cell = live
    for link, expected in ((" from err", True), ("", True), (" from None", False)):
        failed = await cell(
            "try:\n"
            "    {}['missing_name']\n"
            "except KeyError as err:\n"
            f"    raise RuntimeError('wrap'){link}"
        )
        assert failed.error_code == "python_exception"
        text = failed.model_observation()
        assert "RuntimeError: wrap" in text
        assert ("KeyError: 'missing_name'" in text) == expected


def test_wide_deep_and_cyclic_exception_traces_are_bounded():
    deep = ValueError("deepest")
    for _ in range(20):
        deep = ExceptionGroup("nested", [deep])
    cycle = ValueError("cycle")
    cycle.__cause__ = cycle
    wide = [ValueError("🙂" * 2000) for _ in range(20)]
    lines = _clean_traceback(ExceptionGroup("root", [cycle, deep, *wide]), "test")
    assert len(lines) <= 24 and all(len(line.encode()) <= 1024 for line in lines)
    text = "\n".join(lines)
    assert "cycle" in text and "🙂" in text and "deepest" not in text
    assert "Additional exceptions omitted" in text


@pytest.mark.parametrize("code", [
    "t = asyncio.create_task(asyncio.sleep(30))\nt.cancel()\nawait t",
    "asyncio.current_task().cancel()\nawait asyncio.sleep(0)",
])
async def test_python_cancelled_error_is_not_a_host_interrupt(live, code):
    _, cell = live
    cancelled = await cell(f"import asyncio\nmarker = 42\n{code}")
    assert cancelled.status == "error" and cancelled.error_code == "python_exception"
    assert cancelled.output.error_name == "CancelledError"
    assert "await " in cancelled.model_observation()
    assert "cancelled by the host" not in cancelled.model_observation()
    follow = await cell("marker")
    assert follow.ok and follow.generation == cancelled.generation
    assert follow.output.text().strip() == "42"


@pytest.mark.parametrize("intent", ["stop", "steer", "timeout"])
async def test_host_interrupt_preserves_partial_effects_and_reports_origin(live, intent):
    manager, cell = live
    started = asyncio.Event()
    run = asyncio.create_task(cell(
        "import asyncio\n"
        "markers = ['before']\n"
        "try:\n"
        "    print('ready', flush=True)\n"
        "    await asyncio.sleep(30)\n"
        "finally:\n"
        "    markers.append('finally')",
        timeout_s=0.5 if intent == "timeout" else 15,
        on_chunk=lambda chunk: started.set() if "ready" in chunk.get("text", "") else None,
    ))
    try:
        await asyncio.wait_for(started.wait(), timeout=10)
        if intent != "timeout":
            control = await manager.interrupt(CHAT, intent=intent)
            assert control["status"] == "requested"
        result = await asyncio.wait_for(run, timeout=8)
    finally:
        if not run.done():
            run.cancel()
            await asyncio.gather(run, return_exceptions=True)
    if intent == "timeout":
        assert result.status == "timed_out" and result.error_code == "kernel_cell_timeout"
        assert "deadline" in result.error_message
    else:
        assert result.status == "cancelled" and result.error_code == "kernel_cell_cancelled"
        assert intent.title() in result.error_message
    assert not result.hard_restarted and "still live" in result.model_observation()
    follow = await cell("markers")
    assert follow.ok and follow.generation == result.generation
    assert follow.output.text().strip() == "['before', 'finally']"

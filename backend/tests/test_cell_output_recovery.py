"""A bounded model preview must let the next cell read the missing text once."""

import re
from types import SimpleNamespace

import pytest

from external_context import DEFAULT_EXPANSION_CHARS, SessionContextService, register_context_router
from kernel_runtime.integration import register_ipython_tool
from observability.operational_log import mirror_activity
from run_context import Variant1RunContext, bind_run_context
from tests.support.conversation_sessions import open_sessions
from tests.test_session_catalog import catalog_stack  # noqa: F401 (fixture)
from text_limits import head_tail_text
from tool_runner import ToolRunnerPorts, _cell_preview, execute_tool_batch
from tools import MAX_RESULT_CHARS
from work_fabric.capabilities import register_work_fabric_tools
from work_fabric.service import WorkService


def test_unretained_output_has_no_invented_continuation():
    text = "opening" + "x" * MAX_RESULT_CHARS + "verdict"
    for fields in ({}, {"execution_id": "cell_" + "a" * 32}, {"output_text_offset": 0, "execution_id": "invalid"}):
        receipt = SimpleNamespace(result_metadata={"projection": "kernel-execution-v2", **fields})
        assert _cell_preview(text, MAX_RESULT_CHARS, receipt) == head_tail_text(text, MAX_RESULT_CHARS)


@pytest.mark.parametrize("cap", [0, 2, 80, 500, MAX_RESULT_CHARS])
def test_recovery_offsets_ignore_mount_prefix_and_fit_the_budget(cap):
    prefix = "Mounted tools\n\n"
    text = ("a€☃\n" * 3_000) + "verdict"
    receipt = SimpleNamespace(result_metadata={
        "projection": "kernel-execution-v2", "output_text_offset": len(prefix), "execution_id": "cell_" + "b" * 32,
    })
    preview = _cell_preview(prefix + text, cap, receipt)
    assert len(preview) <= cap
    if cap < 500:
        assert "session.context" not in preview
        return
    start, stop = map(int, re.search(r"retained output \[(\d+):(\d+)\]", preview).groups())
    assert preview.startswith(prefix + text[:start] + "\n[… ")
    assert preview.endswith("…]\n" + text[stop:])
    assert f"{stop-start} characters omitted" in preview


@pytest.mark.asyncio
async def test_provider_preview_recovers_committed_output_without_repeating_the_action(catalog_stack, tmp_path, capsys):
    registry, enabled, runtimes, artifacts, broker, catalog, kernel = catalog_stack
    sessions = open_sessions(tmp_path / "sessions")
    chat = sessions.create_session()
    sessions.append_messages(chat, [{"role": "user", "text": "Read the missing middle of the result"}])
    reader = SessionContextService(database_path=str(tmp_path / "reader.sqlite3"),
        sessions=sessions, kernel=kernel, artifacts=artifacts, runtimes=runtimes)
    runtime = SimpleNamespace(session_context=reader, registry=registry, broker=broker,
        session_runtimes=runtimes, catalog=catalog, kernel=kernel,
        work=WorkService.open(str(tmp_path / "work.sqlite3")))
    catalog.host = SimpleNamespace(registry=registry, require_runtime=lambda: runtime)
    register_context_router(catalog.host)
    register_work_fabric_tools(catalog.host)
    register_ipython_tool(registry, lambda: runtime)
    enabled.update(tool.name for tool in registry.all())
    catalog.reconcile_registry()
    runtimes.ensure_runtime(chat, is_new=True)
    broker.outer_call_repository = runtimes.repository
    context = Variant1RunContext.create(source="chat", session_id=chat, run_id="recover", metadata={"chat_id": chat})

    async def ignore(*args, **kwargs):
        pass

    async def emit(event, **fields):
        mirror_activity({"event": event, **fields})

    async def run(call_id, code, **options):
        action = {"tool": "ipython", "id": call_id, "args": {"code": code, **options}}
        batch = await execute_tool_batch([{"a": action, "tool": registry.get("ipython"), "status": "ok"}],
            ports=ToolRunnerPorts(emit, ignore, lambda text, limit: text[:limit], MAX_RESULT_CHARS),
            broker=broker, should_stop=None)
        outcome = batch.outcomes[0]
        assert outcome["ok"], outcome["model_result"][:500]
        return outcome

    line = 'x"\\\n'
    original = "first" + line * 2_500 + "中€-missing-verdict-" + "z" * 12_000 + "last"
    code = ("writes = globals().get('writes', 0) + 1\n"
            f"print('first' + {line!r} * 2500 + '中€-missing-verdict-' + 'z' * 12000 + 'last')")
    try:
        with bind_run_context(context):
            outcome = await run("produce", code, category="build")
            preview = outcome["model_result"]
            assert outcome["truncated"] and len(preview) <= MAX_RESULT_CHARS
            assert "missing-verdict" not in preview and preview.endswith("last")
            assert (await run("produce", code, category="build"))["model_result"] == preview
            logs = [line for line in capsys.readouterr().out.splitlines() if "event=tool:result" in line]
            assert len(logs) == 2
            for line in logs:
                assert "preview_clipped=true" in line and f"source_chars={outcome['source_chars']}" in line
                assert f"visible_chars={len(preview)}" in line and "Build mounted" not in line
            gap = re.search(r"retained output \[(\d+):(\d+)\]", preview)
            start, stop = map(int, gap.groups())
            assert preview.endswith(original[stop:]) and original[:start] in preview
            # Send the suggested read through the actual CPython and handle bridge.
            snippet = preview.split("Read without rerunning the cell:\n", 1)[1].split("\nUse cell_page", 1)[0]
            first = await run("read-gap", snippet)
            assert not first["truncated"]
            assert first["model_result"] == original[start:start + DEFAULT_EXPANSION_CHARS].strip()
            assert "missing-verdict" in first["model_result"]
            tail = await run("read-next", (
                "assert writes == 1\n"
                "history = session.context()\n"
                "more = history.expand(source_id=cell_page['source']['source_id'], "
                "part='text', offset=cell_page['next_offset'])\n"
                "print(more['text'])"
            ))
            assert not tail["truncated"]
            assert tail["model_result"] == original[start + DEFAULT_EXPANSION_CHARS:start + DEFAULT_EXPANSION_CHARS * 2]
            cursor_check = await run("cursor-check", (
                "for method, args in [(history.read, {}), (history.search, {'query':'missing'})]:\n"
                "    cursor = method(limit=1, **args)['next_cursor']\n"
                "    assert cursor is not None\n"
                "    assert method(cursor=cursor, **args) == method(after=cursor, **args)\n"
                "print('pages match')"
            ))
            assert cursor_check["model_result"] == "pages match"
    finally:
        await kernel.shutdown()

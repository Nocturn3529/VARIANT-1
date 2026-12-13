"""Replays of browser calls from an interactive, multi-tab Python session."""

from types import SimpleNamespace

import pytest

import browser_fabric.capabilities as capabilities
from browser_fabric import BrowserInputRejected, BrowserUnknownEffect, ManagedPlaywrightAdapter
from kernel_runtime.worker_bridge import _decode_host_result, _encode_host_argument
from test_browser_chat_ownership import Deck, chat_context, setup
from test_browser_fabric_phase4 import FakeCapabilityBroker, capability_context
from test_kernel_runtime import kernel_stack  # noqa: F401
from test_remote_handles import RecordingBridge
from tool_core import ToolError
import tools_web


class EditorDeck(Deck):
    reject = None

    async def request(self, command):
        result = await super().request(command)
        if command["action"] == "read":
            result["elements"] = [
                {"ref": "b1-1", "role": "textbox", "name": "Ask"},
                {"ref": "b1-2", "role": "button", "name": "Submit"},
            ]
        if self.reject and command["action"] == self.reject[0]:
            _, code, phase = self.reject
            return {"ok": False, "code": code, "phase": phase,
                    "error": f"Rejected {command.get('keys') or command.get('text')}"}
        return result


@pytest.fixture
async def editor(tmp_path):
    deck = EditorDeck()
    fabric, binding = setup(tmp_path, deck)
    runtime = SimpleNamespace(browser=fabric, broker=FakeCapabilityBroker())
    host = SimpleNamespace(require_runtime=lambda: runtime, remote_handle_routers={})
    capabilities.register_browser_fabric_tools(host)
    ctx = capability_context(binding.scope)
    try:
        with chat_context(fabric, binding):
            session = await fabric.open_session(kind="embedded", scope=binding.scope)
            binding.attach(session.session_id)
            page = fabric.page_ref(session.session_id)
            target = fabric.store.get_target(page.target_id)
            identity = capabilities._page_handle(host, ctx, session, target)["$variant1_handle"]
            route = host.remote_handle_routers["browser"]
            yield SimpleNamespace(
                deck=deck, fabric=fabric, scope=binding.scope, ctx=ctx,
                page=page, identity=identity, route=route,
            )
    finally:
        await fabric.shutdown()


@pytest.mark.asyncio
async def test_owner_view_is_distinct_from_agent_current_and_is_refreshed_per_tab(editor):
    e = editor
    own, = e.deck.tabs.values()
    own.update(active=False, opened_by="agent", opened_run_id="first-run", kept="shown",
               shown=False, storage_scope="chat_until_quit")
    e.deck.add("chat-a", "visible", "https://same.test/")
    e.deck.tabs["visible"].update(opened_by="user", shown=True, storage_scope="chat_until_quit")
    e.deck.add("chat-b", "foreign", "https://same.test/")
    session = e.identity["metadata"]["session"]["$variant1_handle"]
    bridge = RecordingBridge()

    async def inventory():
        return _decode_host_result(await e.route(e.ctx, session, "pages", {}), bridge)

    pages = await inventory()
    current, active = pages["current"], pages["active"]
    assert len(pages["items"]) == 2 and current.id == e.page.target_id != active.id
    assert current.owner_chat_id == active.owner_chat_id == current.session.owner_chat_id == "chat-a"
    assert current.active is False and current.shown is False and current.kept == "shown"
    assert current.opened_run_id == "first-run" and current.opened_by == "agent"
    assert active.active is True and active.shown is True and active.opened_by == "user"
    assert active.kept is None and active.opened_run_id is None
    assert active.storage_scope == "chat_until_quit"
    assert "owner_chat_id='chat-a'" in repr(current) and "opened_by='agent'" in repr(current)
    assert "foreign" not in repr(pages) and "chat-b" not in repr(pages)
    assert _encode_host_argument(current) == current.identity and "active" not in current.identity
    await e.route(e.ctx, active.identity, "evaluate", {"expression": "document.title"})
    own.clear()
    own.update(id=e.page.target_id, owner_chat_id="chat-a", opened_by="user", active=False,
               kept="shown", shown="false", opened_run_id="wrong", storage_scope="unverified")
    e.deck.tabs["visible"]["active"] = False
    updated = await inventory()
    assert updated["active"] is None and updated["current"].id == current.id
    latest = updated["current"]
    assert latest.opened_by == "user" and latest.kept is None and latest.opened_run_id is None
    assert latest.storage_scope is None and latest.shown is None
    assert current.opened_by == "agent" and current.kept == "shown"


@pytest.mark.asyncio
async def test_observed_handle_shortcuts_keep_original_identity(editor):
    e = editor
    wire = await e.route(e.ctx, e.identity, "observe", {})
    bridge = RecordingBridge()
    result = _decode_host_result(wire, bridge)
    page = result.page
    assert result.session.current is result.session["current"] is page
    assert result.text == page.text == page["text"] == "Visible owned page"
    assert "text" not in page.metadata and not bridge.calls
    assert _encode_host_argument(page) == page.identity
    field = result.find_elements(role="textbox")[0]
    page.fill(field, "an edit")
    call = _encode_host_argument(bridge.calls[-1][1])
    await e.route(e.ctx, call["handle"], call["method"], call["arguments"])
    fill, = [c for c in e.deck.commands if c["action"] == "fill"]
    assert (fill["tab_id"], fill["target"], fill["text"]) == (page.id, "b1-1", "an edit")
    with pytest.raises(ToolError, match="editable"):
        await e.route(e.ctx, page.identity, "fill", {"element": result.elements[1].identity, "text": "x"})
    other = await e.fabric.new_page(e.page.session_id, scope=e.scope)
    with pytest.raises(ToolError, match="another tab"):
        await e.route(e.ctx, {**page.identity, "id": other.target_id}, "fill", call["arguments"])
    await e.fabric.navigate(e.page, "https://example.test/different", scope=e.scope)
    with pytest.raises(ToolError, match="stale"):
        await e.route(e.ctx, page.identity, "fill", call["arguments"])
    assert len([c for c in e.deck.commands if c["action"] == "fill"]) == 1


@pytest.mark.asyncio
async def test_background_read_does_not_change_the_selected_page(editor):
    e = editor
    other = await e.fabric.new_page(e.page.session_id, scope=e.scope)
    old_tab = _decode_host_result({"$variant1_handle": e.identity}, RecordingBridge())
    with pytest.raises(AttributeError, match="observe"):
        _ = old_tab.text
    await tools_web.browser_read({"target_id": old_tab.identity})
    read = [c for c in e.deck.commands if c["action"] == "read"][-1]
    assert read["tab_id"] == e.page.target_id
    assert e.fabric.session(e.page.session_id).current_target_id == other.target_id
    result = _decode_host_result(await e.route(e.ctx, e.identity, "observe", {}), RecordingBridge())
    with pytest.raises(AttributeError, match="pages"):
        _ = result.session.current
    start = len(e.deck.commands)
    for bad in ({}, 5, [], {**old_tab.identity, "kind": "element"},
                {**old_tab.identity, "generation": old_tab.generation + 1}):
        with pytest.raises(ToolError):
            await tools_web.browser_read({"target_id": bad})
    assert not any(c["action"] in {"read", "activate_page", "new_page"} for c in e.deck.commands[start:])


@pytest.mark.asyncio
@pytest.mark.parametrize("arg", [None, False, 0, "", {"text": "東京 ' 🌱", "array": [1, None]}])
async def test_evaluate_distinguishes_omission_from_json_arguments(editor, arg):
    e = editor
    bridge = RecordingBridge()
    page = _decode_host_result({"$variant1_handle": e.identity}, bridge)
    page.evaluate("document.title")
    page.evaluate("(x) => x", arg=arg)
    for _, call in bridge.calls:
        await e.route(e.ctx, call["handle"], call["method"], call["arguments"])
    await e.fabric.evaluate(e.page, "document.title", scope=e.scope)
    await e.fabric.evaluate(e.page, "(x) => x", arg=arg, scope=e.scope)
    calls = [c for c in e.deck.commands if c["action"] == "evaluate"]
    assert len(calls) == 4
    for bare, explicit in (calls[:2], calls[2:]):
        assert "arg" not in bare and "arg" in explicit
        assert type(explicit["arg"]) is type(arg) and explicit["arg"] == arg


@pytest.mark.asyncio
async def test_selector_wait_does_not_default_to_a_fixed_sleep(editor):
    e = editor
    await e.route(e.ctx, e.identity, "wait", {"selector": ".reply", "timeout_ms": 1200})
    await e.fabric.wait(e.page, selector=".busy", state="hidden", timeout_ms=1000, scope=e.scope)
    waits = [c for c in e.deck.commands if c["action"] == "wait"]
    assert [(c["condition"], c["selector"], c["state"], c["timeout_ms"]) for c in waits] == [
        ("element", ".reply", "visible", 1200), ("element", ".busy", "hidden", 1000),
    ]


@pytest.mark.asyncio
@pytest.mark.parametrize("action,code,phase,rejected", [
    ("keys", "UNSUPPORTED_BROWSER_KEY", "keys", True),
    ("fill", "FILL_NOT_EDITABLE", "fill", True),
    ("fill", "FILL_UNCONFIRMED", "fill", False),
    ("keys", "UNSUPPORTED_BROWSER_KEY", "wrong-phase", False),
])
async def test_redacted_rejection_is_distinct_from_uncertain_edits(editor, action, code, phase, rejected):
    e = editor
    observation = await e.route(e.ctx, e.identity, "observe", {})
    field = observation["elements"][0]["$variant1_handle"]
    marker = "sample text for a private editor"
    e.deck.reject = (action, code, phase)
    arguments = {"keys": marker} if action == "keys" else {"element": field, "text": marker}
    with pytest.raises(ToolError) as error:
        await e.route(e.ctx, e.identity, action, arguments)
    assert error.value.code == ("browser_input_rejected" if rejected else "browser_unknown_effect")
    assert isinstance(error.value.__cause__, BrowserInputRejected if rejected else BrowserUnknownEffect)
    cause = error.value
    while cause is not None:
        assert marker not in str(cause)
        cause = cause.__cause__
    command, = [c for c in e.deck.commands if c["action"] == action]
    op = e.fabric.store.get_operation(command["operation_id"])
    assert op.state == ("failed" if rejected else "unknown_effect")
    assert marker not in op.diagnostic

@pytest.mark.asyncio
async def test_managed_evaluation_omitted_and_explicit_null(tmp_path):
    from unittest.mock import AsyncMock

    page = SimpleNamespace(evaluate=AsyncMock(return_value=7))
    adapter = ManagedPlaywrightAdapter(str(tmp_path / "profile"))
    await adapter._perform_core(page, "evaluate", {"expression": "1 + 6"})
    await adapter._perform_core(page, "evaluate", {"expression": "x => x", "arg": None})
    assert [c.args for c in page.evaluate.await_args_list] == [("1 + 6",), ("x => x", None)]


@pytest.mark.asyncio
async def test_kernel_browser_call_shapes_and_redacted_errors(kernel_stack, tmp_path):
    from browser_fabric import bind_browser_fabric
    from tools import register_builtins
    from work_fabric.capabilities import register_work_fabric_tools
    from work_fabric.service import WorkService

    manager, runtimes, _ = kernel_stack
    deck = EditorDeck()
    deck.add("chat-b", "other-chat")
    deck.add("chat-a", "url:mine", "about:blank")
    deck.tabs["url:mine"].update(opened_by="user", shown=True, storage_scope="chat_until_quit")
    fabric, binding = setup(tmp_path / "browser", deck)
    service = WorkService.open(str(tmp_path / "work.sqlite3"), worker_id="input-test")
    runtime = SimpleNamespace(
        browser=fabric, broker=manager.broker, registry=manager.broker.registry,
        kernel=manager, work=service, session_artifacts=manager.artifact_store,
    )
    host = SimpleNamespace(require_runtime=lambda: runtime, remote_handle_routers={})
    manager.catalog_service.host = host
    register_builtins(runtime.registry, web_search_handler=lambda _: None)
    register_work_fabric_tools(host)
    capabilities.register_browser_fabric_tools(host)
    manager.broker.enabled_resolver = lambda: {tool.name for tool in runtime.registry.all()}
    manager.catalog_service.enabled_resolver = manager.broker.enabled_resolver
    manager.catalog_service.reconcile_registry()

    async def run(name, code):
        return await manager.execute(
            chat_id=binding.scope.chat_id, code=code, run_id=name, outer_tool_call_id=name,
        )

    try:
        runtimes.ensure_runtime(binding.scope.chat_id, is_new=True)
        manager.catalog_service.select(binding.scope.chat_id, "explore")
        with chat_context(fabric, binding), bind_browser_fabric(fabric, host):
            result = await run("open", """
r = browser.navigate("https://fixture.test/", kind="embedded")
tabs = r.session.pages()
p, = tabs['items']
assert r.owner_chat_id == p.owner_chat_id == p.session.owner_chat_id == session.status()['chat_id']
assert tabs['active'].id == tabs['current'].id == p.id
assert p.active and p.shown and p.opened_by == "user" and p.storage_scope == "chat_until_quit"
assert "owner_chat_id=" in repr(p) and "owner_chat_id=" in repr(r)
assert p.tab_id == 'url:mine' and browser.read(tab_id=p.tab_id).page.id == p.id
read = browser.read(target_id=p)
assert read.page.text == read.text == "Visible owned page"
assert read.session.current.id == p.id
read.page.fill(read.find_elements(role="textbox")[0], "hello")
p.wait(selector=".response", timeout_ms=300)
p.evaluate("(x) => x", arg=None)
p.evaluate("document.title")
""")
            assert result.ok, result.output.text()
            called = [c for c in deck.commands if c["action"] == "evaluate"]
            assert len(called) == 2 and called[0]["arg"] is None and "arg" not in called[1]
            assert [c["text"] for c in deck.commands if c["action"] == "fill"] == ["hello"]
            deck.reject = ("keys", "UNSUPPORTED_BROWSER_KEY", "keys")
            rejected = await run("invalid", 'p.keys("private test sentence")')
            assert not rejected.ok
            assert "Unsupported browser key" in rejected.output.text()
            assert "private test sentence" not in rejected.output.text()
            recovered = await run("read", "print(toolbelt.last_failure())\nprint(p.observe().text)")
            assert recovered.ok, recovered.output.text()
            assert "private test sentence" not in recovered.output.text()
            assert "Visible owned page" in recovered.output.text()
    finally:
        await manager.shutdown()
        await fabric.shutdown()
        await service.shutdown()

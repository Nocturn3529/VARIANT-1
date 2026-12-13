"""Real embedded adapter/store regressions for chat-owned live tab reconciliation."""
import asyncio
from contextlib import contextmanager

import pytest

from browser_fabric import (
    BrowserBinding, BrowserNotFound, BrowserScopeMismatch, BrowserStaleReference, BrowserUnavailable,
    bind_browser_binding, bind_browser_fabric, create_browser_fabric,
)
from work_fabric.scope import WorkScope
import tools_web as tools
from run_context import Variant1RunContext, bind_run_context


class Deck:
    def __init__(self):
        self.tabs = {}
        self.commands = []
        self.inventory_error = False

    def add(self, owner, identity, url="https://example.test/", active=True):
        self.tabs[identity] = {"id": identity, "owner_chat_id": owner,
                               "url": url, "title": identity, "active": active}

    async def request(self, command):
        self.commands.append(dict(command))
        owner = command["owner_chat_id"]  # Every RPC must carry its durable owner.
        action = command["action"]
        owned = lambda: [dict(t) for t in self.tabs.values() if t["owner_chat_id"] == owner]
        if action == "tabs":
            if self.inventory_error:
                raise RuntimeError("host unavailable")
            return {"ok": True, "tabs": owned()}
        target = command.get("tab_id", "")
        if action == "new_page":
            if target in self.tabs and self.tabs[target]["owner_chat_id"] != owner:
                raise RuntimeError("TAB_OWNER_MISMATCH")
            if target not in self.tabs:
                self.add(owner, target, command.get("url", "about:blank"))
            return {"ok": True, "target": dict(self.tabs[target]), "tabs": owned()}
        if action == "close_page":
            if target in self.tabs and self.tabs[target]["owner_chat_id"] == owner:
                del self.tabs[target]
            return {"ok": True, "tabs": owned()}
        if target not in self.tabs or self.tabs[target]["owner_chat_id"] != owner:
            raise RuntimeError("TAB_NOT_FOUND")
        row = self.tabs[target]
        state = {**row, "tab_id": target}
        if action == "navigate":
            row["url"] = command["url"]
            state["url"] = command["url"]
        if action in {"downloads", "drain_downloads"}:
            return {"ok": True, "downloads": [], "state": state}
        if action == "read":
            return {"ok": True, "state": state, "text": "Visible owned page", "elements": row.get("elements", [])}
        if action == "evaluate":
            return {"ok": True, "state": state, "value": {"document_id": target, "url": row["url"]}}
        return {"ok": True, "state": state}


def setup(tmp_path, deck):
    fabric = create_browser_fabric(data_dir=str(tmp_path), embedded_request=deck.request)
    binding = BrowserBinding(owner_kind="chat", owner_id="chat-a", scope=WorkScope(chat_id="chat-a"))
    return fabric, binding


@contextmanager
def chat_context(fabric, binding):
    context = Variant1RunContext.create(source="chat", work_scope=binding.scope, chat_session=object())
    with bind_run_context(context), bind_browser_fabric(fabric), bind_browser_binding(binding):
        yield


@pytest.mark.asyncio
async def test_implicit_page_creation_is_distinct_from_model_opening_a_tab(tmp_path):
    deck = Deck()
    fabric, binding = setup(tmp_path, deck)
    try:
        with chat_context(fabric, binding):
            await tools.browser_navigate({"url": "https://video.test/", "kind": "embedded"})
            sid = binding.fabric_session_id
            await fabric.new_page(sid, url="https://login.test/", scope=binding.scope)
            await fabric.new_page(sid, scope=binding.scope)
            pages = [c for c in deck.commands if c["action"] == "new_page"]
            assert [(c["url"], c.get("internal")) for c in pages] == [
                ("about:blank", True),
                ("https://login.test/", None),
                ("about:blank", None),
            ]
            assert all(c["owner_chat_id"] == "chat-a" and c["run_id"] for c in pages)
            navigation, = [c for c in deck.commands if c["action"] == "navigate"]
            assert navigation["tab_id"] == pages[0]["tab_id"]
            assert navigation["url"] == "https://video.test/" and "internal" not in navigation
            # Plain reads and inventory reconciliation must not select a tab.
            start = len(deck.commands)
            await tools.browser_read({})
            assert not any(c["action"] in {"new_page", "activate_page", "navigate"}
                           for c in deck.commands[start:])
    finally:
        await fabric.shutdown()


@pytest.mark.asyncio
@pytest.mark.parametrize("adopt", [False, True])
async def test_embedded_initial_url_navigates_once_on_the_actual_page(tmp_path, adopt):
    deck = Deck()
    deck.add("chat-b", "foreign")
    if adopt:
        deck.add("chat-a", "other", active=False)
        deck.add("chat-a", "user-blank", "about:blank")
    fabric, binding = setup(tmp_path, deck)
    try:
        with chat_context(fabric, binding):
            session = await fabric.open_session(
                kind="embedded", initial_url="https://start.test/", scope=binding.scope,
            )
            opened = [c for c in deck.commands if c["action"] == "new_page"]
            if adopt:
                assert not opened
                expected = "user-blank"
            else:
                blank, = opened
                assert blank["internal"] is True and blank["url"] == "about:blank"
                expected = blank["tab_id"]
            nav, = [c for c in deck.commands if c["action"] == "navigate"]
            assert nav["tab_id"] == expected and nav["owner_chat_id"] == "chat-a"
            assert nav["url"] == "https://start.test/" and "internal" not in nav
            assert fabric.store.get_target(session.current_target_id).backend_target_id == expected
    finally:
        await fabric.shutdown()


@pytest.mark.asyncio
async def test_embedded_initial_url_does_not_guess_between_inactive_tabs(tmp_path):
    deck = Deck()
    deck.add("chat-a", "first", active=False)
    deck.add("chat-a", "second", active=False)
    fabric, binding = setup(tmp_path, deck)
    try:
        with pytest.raises(BrowserUnavailable, match="current embedded tab"):
            await fabric.open_session(
                kind="embedded", initial_url="https://start.test/", scope=binding.scope,
            )
        assert not any(c["action"] in {"new_page", "navigate", "activate_page"} for c in deck.commands)
    finally:
        await fabric.shutdown()


@pytest.mark.asyncio
@pytest.mark.parametrize("adopt", [False, True])
async def test_embedded_resume_does_not_present_or_overwrite_a_live_page(tmp_path, adopt):
    deck = Deck()
    if adopt:
        deck.add("chat-a", "user", "https://user.test/")
    fabric, binding = setup(tmp_path, deck)
    binding.resume_url = "https://saved.test/"
    try:
        with chat_context(fabric, binding):
            await tools.browser_read({"kind": "embedded"})
            opened = [c for c in deck.commands if c["action"] == "new_page"]
            if adopt:
                assert not opened and deck.tabs["user"]["url"] == "https://user.test/"
            else:
                restored, = opened
                assert restored["internal"] is True and restored["url"] == "https://saved.test/"
            assert not any(c["action"] in {"navigate", "activate_page"} for c in deck.commands)
    finally:
        await fabric.shutdown()


@pytest.mark.asyncio
async def test_recovered_saved_targets_are_silent(tmp_path):
    deck = Deck()
    first, binding = setup(tmp_path, deck)
    try:
        session = await first.open_session(
            kind="embedded", initial_url="https://saved.test/", scope=binding.scope,
        )
    finally:
        await first.shutdown()
    deck.tabs.clear()
    deck.commands.clear()
    second, _ = setup(tmp_path, deck)
    try:
        await second.acquire_session(session.session_id, scope=binding.scope)
        restored, = [c for c in deck.commands if c["action"] == "new_page"]
        assert restored["internal"] is True and restored["url"] == "https://saved.test/"
        assert not any(c["action"] in {"navigate", "activate_page"} for c in deck.commands)
    finally:
        await second.shutdown()


@pytest.mark.asyncio
async def test_embedded_fill_distinguishes_selectors_from_stale_references(tmp_path):
    deck = Deck()
    fabric, binding = setup(tmp_path, deck)
    try:
        with chat_context(fabric, binding):
            await tools.browser_read({"kind": "embedded"})
            with pytest.raises(tools.ToolError, match=r"element handle from browser.read.*CSS"):
                await tools.browser_fill({"target": 'input[name="search_query"]', "text": "demo"})
            with pytest.raises(tools.ToolError, match="element reference is stale"):
                await tools.browser_fill({"target": "[b1-99]", "text": "demo"})
            assert not any(c["action"] == "fill" for c in deck.commands)
    finally:
        await fabric.shutdown()


@pytest.mark.asyncio
async def test_missing_current_rebinds_owned_visible_tab_without_duplicate(tmp_path):
    deck = Deck()
    fabric, binding = setup(tmp_path, deck)
    try:
        with chat_context(fabric, binding):
            await tools.browser_navigate({"url": "https://first.test/", "kind": "embedded"})
            old = fabric.page_ref(binding.fabric_session_id)
            deck.tabs.clear()
            deck.add("chat-a", "url:user-opened", "https://user.test/")
            deck.add("chat-b", "url:foreign", "https://foreign.test/")
            start = len(deck.commands)
            result = await tools.browser_read({})
            assert "https://user.test/" in result
            assert not any(c["action"] == "new_page" for c in deck.commands[start:])
            session = fabric.session(binding.fabric_session_id)
            assert fabric.store.get_target(session.current_target_id).backend_target_id == "url:user-opened"
            assert fabric.store.get_target(old.target_id).state == "closed"
            with pytest.raises(BrowserNotFound):
                await fabric.observe(old, scope=binding.scope)
            assert deck.tabs["url:foreign"]["url"] == "https://foreign.test/"
    finally:
        await fabric.shutdown()


@pytest.mark.asyncio
async def test_empty_owned_inventory_creates_one_fresh_page_and_does_not_adopt_foreign(tmp_path):
    deck = Deck()
    fabric, binding = setup(tmp_path, deck)
    try:
        scope = binding.scope
        session = await fabric.open_session(kind="embedded", scope=scope)
        old = fabric.page_ref(session.session_id)
        deck.tabs.clear()
        deck.add("chat-b", "foreign")
        start = len(deck.commands)
        await asyncio.gather(*(fabric.reconcile_current_page(session.session_id, scope=scope) for _ in range(2)))
        replacement, = [c for c in deck.commands[start:] if c["action"] == "new_page"]
        assert replacement["internal"] is True and replacement["url"] == "about:blank"
        assert len([t for t in deck.tabs.values() if t["owner_chat_id"] == "chat-a"]) == 1
        assert "foreign" in deck.tabs
        assert fabric.page_ref(session.session_id).target_id != old.target_id
    finally:
        await fabric.shutdown()


@pytest.mark.asyncio
async def test_explicit_missing_page_fails_without_retarget_or_replay(tmp_path):
    deck = Deck()
    fabric, binding = setup(tmp_path, deck)
    try:
        session = await fabric.open_session(kind="embedded", scope=binding.scope)
        page = fabric.page_ref(session.session_id)
        deck.tabs.clear()
        deck.add("chat-a", "replacement")
        start = len(deck.commands)
        with pytest.raises(BrowserUnavailable, match="TAB_NOT_FOUND"):
            await fabric.observe(page, scope=binding.scope)
        assert all(c.get("tab_id") != "replacement" for c in deck.commands[start:])
        assert not any(c["action"] == "new_page" for c in deck.commands[start:])
    finally:
        await fabric.shutdown()


@pytest.mark.asyncio
async def test_reconnect_adopts_owned_inventory_without_restoring_old_ids(tmp_path):
    deck = Deck()
    first, binding = setup(tmp_path, deck)
    session = await first.open_session(kind="embedded", scope=binding.scope)
    await first.shutdown()
    deck.tabs.clear()
    deck.add("chat-a", "after-remount")
    second, _ = setup(tmp_path, deck)
    try:
        start = len(deck.commands)
        recovered = await second.acquire_session(session.session_id, scope=binding.scope)
        assert recovered.generation > session.generation
        assert second.store.get_target(recovered.current_target_id).backend_target_id == "after-remount"
        assert not any(c["action"] == "new_page" for c in deck.commands[start:])
    finally:
        await second.shutdown()


@pytest.mark.asyncio
async def test_chats_keep_separate_sessions_current_pages_and_delete_only_owned_tabs(tmp_path):
    deck = Deck()
    fabric, binding = setup(tmp_path, deck)
    try:
        a = await fabric.open_session(kind="embedded", scope=binding.scope)
        b = await fabric.open_session(kind="embedded", scope=WorkScope(chat_id="chat-b"))
        again = await fabric.open_session(kind="embedded", scope=binding.scope.with_updates(kernel_generation=3))
        assert a.session_id == again.session_id != b.session_id
        assert a.profile_id == b.profile_id
        with pytest.raises(BrowserScopeMismatch):
            await fabric.acquire_session(b.session_id, scope=binding.scope)
        await fabric.delete_chat("chat-a")
        assert all(t["owner_chat_id"] == "chat-b" for t in deck.tabs.values())
        assert fabric.session(b.session_id).state == "active"
        assert fabric.session(a.session_id).state == "closed"
    finally:
        await fabric.shutdown()


@pytest.mark.asyncio
async def test_legacy_host_binding_does_not_transfer_tabs_into_new_chat(tmp_path):
    deck = Deck()
    fabric, binding = setup(tmp_path, deck)
    try:
        legacy = await fabric.open_session(kind="embedded")
        binding.fabric_session_id = legacy.session_id
        with chat_context(fabric, binding):
            _, owned = await tools._ensure_session({"kind": "embedded"})
        assert owned.session_id != legacy.session_id
        assert fabric.session(legacy.session_id).state == "active"
        assert len(deck.tabs) == 2
    finally:
        await fabric.shutdown()


@pytest.mark.asyncio
async def test_failed_inventory_keeps_durable_targets_and_never_creates_page(tmp_path):
    deck = Deck()
    fabric, binding = setup(tmp_path, deck)
    try:
        session = await fabric.open_session(kind="embedded", scope=binding.scope)
        deck.inventory_error = True
        start = len(deck.commands)
        with pytest.raises(BrowserUnavailable, match="host unavailable"):
            await fabric.reconcile_current_page(session.session_id, scope=binding.scope)
        assert fabric.page_ref(session.session_id).target_id == session.current_target_id
        assert [c["action"] for c in deck.commands[start:]] == ["tabs"]
    finally:
        await fabric.shutdown()


@pytest.mark.asyncio
async def test_live_current_page_survives_other_owned_tab_selection(tmp_path):
    deck = Deck()
    fabric, binding = setup(tmp_path, deck)
    try:
        session = await fabric.open_session(kind="embedded", scope=binding.scope)
        for row in deck.tabs.values():
            row["active"] = False
        deck.add("chat-a", "selected-by-user")
        current = await fabric.reconcile_current_page(session.session_id, scope=binding.scope)
        assert current.current_target_id == session.current_target_id
        assert current.revision == session.revision
        await fabric.preferences.refresh_state("chat-a")
        assert fabric.session(session.session_id).revision == current.revision
    finally:
        await fabric.shutdown()


@pytest.mark.asyncio
async def test_reappearing_owned_tab_reuses_identity_with_new_document_epoch(tmp_path):
    deck = Deck()
    fabric, binding = setup(tmp_path, deck)
    try:
        session = await fabric.open_session(kind="embedded", scope=binding.scope)
        original = fabric.page_ref(session.session_id)
        backend_id = fabric.store.get_target(original.target_id).backend_target_id
        deck.tabs.clear()
        empty = await fabric.reconcile_current_page(session.session_id, scope=binding.scope, create_if_empty=False)
        assert empty.current_target_id == ""
        deck.add("chat-a", backend_id, "https://restored.test/")
        restored = await fabric.reconcile_current_page(session.session_id, scope=binding.scope)
        assert restored.current_target_id == original.target_id
        assert len(fabric.targets(session.session_id, include_closed=True)) == 1
        with pytest.raises(BrowserStaleReference):
            await fabric.observe(original, scope=binding.scope)
    finally:
        await fabric.shutdown()


@pytest.mark.asyncio
async def test_connection_check_clears_missing_tab_notice_without_creating_or_replaying(tmp_path):
    deck = Deck()
    first, binding = setup(tmp_path, deck)
    session = await first.open_session(kind="embedded", scope=binding.scope)
    await first.preferences.connection_failed("chat-a", session, BrowserUnavailable("TAB_NOT_FOUND"))
    await first.shutdown()
    deck.tabs.clear()
    deck.add("chat-b", "foreign")
    second, _ = setup(tmp_path, deck)
    try:
        start = len(deck.commands)
        state = await second.preferences.refresh_state("chat-a")
        assert state["state"] == "idle"
        assert "TAB_NOT_FOUND" not in state["message"]
        assert [c["action"] for c in deck.commands[start:]] == ["tabs"]
        deck.add("chat-a", "opened-by-user")
        state = await second.preferences.refresh_state("chat-a")
        assert state["state"] == "ready"
        assert all(c["action"] == "tabs" for c in deck.commands[start:])
        assert set(deck.tabs) == {"foreign", "opened-by-user"}
    finally:
        await second.shutdown()


@pytest.mark.asyncio
@pytest.mark.parametrize("url", ["about:blank", ""])
async def test_relaunch_confirms_blank_by_inventory_without_reopening_or_republishing(tmp_path, url):
    deck = Deck()
    first, binding = setup(tmp_path, deck)
    try:
        session = await first.open_session(kind="embedded", scope=binding.scope)
        # A previous version stored this until the user navigated.
        first.store.update_browser_preference("chat-a", selection={"mode": "embedded"},
            state={"state": "connecting", "browser_session_id": session.session_id})
    finally:
        await first.shutdown()
    deck.tabs.clear()
    deck.add("chat-b", "foreign")
    deck.add("chat-a", "blank", url)
    deck.commands.clear()
    second, _ = setup(tmp_path, deck)
    second.startup()
    published = []

    async def publish(value):
        published.append(value)

    second.preferences.publisher = publish
    try:
        prefs = second.preferences
        ready = await prefs.refresh_state("chat-a")
        assert ready["state"] == "ready" and not ready["message"] and not ready["actions"]
        assert ready["revision"] == 1 and ready["browser_session_id"] == session.session_id
        restored = second.session(session.session_id)
        assert second.store.get_target(restored.current_target_id).backend_target_id == "blank"
        assert await prefs.refresh_state("chat-a") == ready
        assert second.session(session.session_id) == restored
        assert published == [ready]
        deck.inventory_error = True
        failed = await prefs.refresh_state("chat-a")
        assert failed["state"] == "connection_failed" and "host unavailable" in failed["message"]
        assert failed["actions"] == ["select_profile"]
        assert await prefs.refresh_state("chat-a") == failed
        deck.inventory_error = False
        assert await prefs.refresh_state("chat-a") == ready
        del deck.tabs["blank"]
        idle = await prefs.refresh_state("chat-a")
        assert idle["state"] == "idle" and idle["revision"] == ready["revision"]
        assert await prefs.refresh_state("chat-a") == idle
        assert published == [ready, failed, ready, idle]
        assert all(c["action"] == "tabs" and c["owner_chat_id"] == "chat-a" for c in deck.commands)
        assert set(deck.tabs) == {"foreign"}
    finally:
        await second.shutdown()


@pytest.mark.asyncio
@pytest.mark.parametrize("explicit", [True, False])
async def test_blank_open_adopt_reuse_and_observation_are_ready(tmp_path, explicit):
    deck = Deck()
    deck.add("chat-a", "user-tab", "about:blank")
    fabric, binding = setup(tmp_path, deck)
    published = []

    async def publish(value):
        published.append(value["state"])

    fabric.preferences.publisher = publish
    try:
        with chat_context(fabric, binding):
            _, opened = await tools._ensure_session({"kind": "embedded"} if explicit else {})
            before = fabric.preferences.state("chat-a")
            assert before["state"] == "ready" and before["browser_session_id"] == opened.session_id
            _, reused = await tools._ensure_session({})
            assert reused.session_id == opened.session_id
            assert fabric.preferences.state("chat-a") == before
            await tools.browser_read({})
            assert fabric.preferences.state("chat-a") == before
            assert published == (["ready"] if explicit else ["connecting", "ready"])
            assert not any(c["action"] in {"navigate", "new_page", "activate_page"} for c in deck.commands)
    finally:
        await fabric.shutdown()


@pytest.mark.asyncio
async def test_passive_inventory_respects_login_until_the_document_changes(tmp_path):
    deck = Deck()
    deck.add("chat-a", "login", "https://example.test/sign-in")
    deck.tabs["login"]["elements"] = [{"ref": "b1-1", "role": "textbox", "input_type": "password"}]
    fabric, binding = setup(tmp_path, deck)
    try:
        with chat_context(fabric, binding):
            await tools.browser_read({})
            login = fabric.preferences.state("chat-a")
            assert login["state"] == "login_required"
            await tools._ensure_session({})
            assert await fabric.preferences.refresh_state("chat-a") == login
            deck.tabs["login"].update(url="about:blank", elements=[])
            ready = await fabric.preferences.refresh_state("chat-a")
            assert ready["state"] == "ready" and not ready["message"]
            assert ready["revision"] == login["revision"]
    finally:
        await fabric.shutdown()


@pytest.mark.asyncio
@pytest.mark.parametrize("failed", [False, True])
async def test_late_inventory_cannot_overwrite_newer_profile_selection(tmp_path, failed):
    deck = Deck()
    fabric, binding = setup(tmp_path, deck)
    try:
        session = await fabric.open_session(kind="embedded", scope=binding.scope)
        prefs = fabric.preferences
        await prefs.set_selection("chat", "chat-a", {"mode": "embedded"}, 0)
        adapter = fabric._adapters[session.session_id]
        targets = adapter.targets

        async def during_refresh():
            await prefs.set_selection("chat", "chat-a", {"mode": "embedded", "evaluate_enabled": False}, 1)
            deck.inventory_error = failed
            return await targets()

        adapter.targets = during_refresh
        state = await prefs.refresh_state("chat-a")
        assert state["state"] == "idle" and state["revision"] == 2
        assert state["selection"]["evaluate_enabled"] is False and "browser_session_id" not in state
    finally:
        await fabric.shutdown()


@pytest.mark.asyncio
@pytest.mark.parametrize("first_fails", [False, True])
async def test_two_windows_checking_same_selection_use_latest_host_result(tmp_path, first_fails):
    deck = Deck()
    fabric, binding = setup(tmp_path, deck)
    try:
        session = await fabric.open_session(kind="embedded", scope=binding.scope)
        adapter = fabric._adapters[session.session_id]
        targets = adapter.targets
        failures = iter([first_fails, not first_fails])

        async def check():
            deck.inventory_error = next(failures)
            await asyncio.sleep(0)  # Queue the second check behind the session lock.
            return await targets()

        adapter.targets = check
        prefs = fabric.preferences
        first, second = await asyncio.gather(prefs.refresh_state("chat-a"), prefs.refresh_state("chat-a"))
        assert first["state"] == ("connection_failed" if first_fails else "ready")
        assert second["state"] == ("ready" if first_fails else "connection_failed")
        assert prefs.state("chat-a") == second
        assert first["revision"] == second["revision"] == 0
    finally:
        await fabric.shutdown()


@pytest.mark.asyncio
@pytest.mark.parametrize("method", ["new_page", "start_trace"])
async def test_wrong_chat_cannot_wake_a_dormant_browser(tmp_path, method):
    deck = Deck()
    first, binding = setup(tmp_path, deck)
    try:
        saved = await first.open_session(kind="embedded", scope=binding.scope)
    finally:
        await first.shutdown()
    deck.tabs.clear()
    deck.commands.clear()
    second, _ = setup(tmp_path, deck)
    try:
        with pytest.raises(BrowserScopeMismatch):
            await getattr(second, method)(saved.session_id, scope=WorkScope(chat_id="chat-b"))
        assert not deck.commands and not deck.tabs
        assert second.session(saved.session_id) == saved
    finally:
        await second.shutdown()


@pytest.mark.asyncio
async def test_inventory_cannot_adopt_another_chats_tab_or_replace_a_valid_target(tmp_path):
    deck = Deck()
    deck.add("chat-a", "mine")
    deck.add("chat-b", "theirs")
    fabric, binding = setup(tmp_path, deck)
    try:
        session = await fabric.open_session(kind="embedded", scope=binding.scope)
        original = fabric.targets(session.session_id)
        adapter = fabric._adapters[session.session_id]

        async def mixed_inventory(command):
            assert command["owner_chat_id"] == "chat-a" and command["action"] == "tabs"
            return {"ok": True, "tabs": [dict(deck.tabs["mine"], title="changed"), deck.tabs["theirs"]]}

        adapter._request = mixed_inventory
        with pytest.raises(BrowserUnavailable, match="owner"):
            await fabric.reconcile_current_page(session.session_id, scope=binding.scope)
        assert fabric.targets(session.session_id) == original
        assert fabric.session(session.session_id) == session
        assert adapter._states["mine"]["title"] == "mine" and "theirs" not in adapter._states
    finally:
        await fabric.shutdown()


@pytest.mark.asyncio
async def test_unrelated_receipt_cannot_confirm_input_observation_or_visibility(tmp_path):
    deck = Deck()
    deck.add("chat-a", "mine")
    fabric, binding = setup(tmp_path, deck)
    try:
        session = await fabric.open_session(kind="embedded", scope=binding.scope)
        page = fabric.page_ref(session.session_id)

        async def wrong_tab(command):
            if command["action"] == "read":
                return {"ok": True, "state": {"tab_id": "other"}, "text": "not mine"}
            if command["action"] == "activate_page":
                return {"ok": True, "shown": True, "target": {"id": "mine", "owner_chat_id": "chat-b"}}
            return {"ok": True}

        fabric._adapters[session.session_id]._request = wrong_tab
        with pytest.raises(BrowserUnavailable, match="tab"):
            await fabric.observe(page, scope=binding.scope)
        assert fabric.store.latest_observation(page.target_id) is None
        with pytest.raises(BrowserUnavailable, match="owner"):
            await fabric.show_page(page, scope=binding.scope)
        assert not (await fabric.mark_page(page, "handoff", scope=binding.scope))["applied"]
    finally:
        await fabric.shutdown()


@pytest.mark.asyncio
async def test_exact_mention_is_read_only_and_cannot_restore_switch_or_substitute_a_tab(tmp_path):
    deck = Deck()
    deck.add("chat-b", "url:theirs")
    deck.add("chat-a", "url:current")
    deck.add("chat-a", "url:requested", active=False)
    first, binding = setup(tmp_path, deck)
    try:
        await first.preferences.set_selection("chat", "chat-a", {"mode": "managed"}, 0)
        with chat_context(first, binding):
            before = first.preferences.state("chat-a")
            await tools.browser_read({"tab_id": "url:requested"})
            read, = [c for c in deck.commands if c["action"] == "read"]
            assert read["tab_id"] == "url:requested" and read["owner_chat_id"] == "chat-a"
            assert not binding.fabric_session_id and first.preferences.state("chat-a") == before
            assert all(c["action"] in {"tabs", "drain_downloads", "downloads", "read"} for c in deck.commands)
            assert all(c.get("tab_id", "url:requested") == "url:requested" for c in deck.commands)
            with pytest.raises(tools.ToolError, match="without session_id"):
                await tools.browser_read({"tab_id": "url:requested", "target_id": "other"})
    finally:
        await first.shutdown()
    del deck.tabs["url:requested"]
    deck.commands.clear()
    second, binding = setup(tmp_path, deck)
    try:
        with chat_context(second, binding):
            for tab_id in ("url:requested", "url:theirs"):
                with pytest.raises(tools.ToolError, match="unavailable in this chat"):
                    await tools.browser_read({"tab_id": tab_id})
            del deck.tabs["url:current"]
            with pytest.raises(tools.ToolError, match="unavailable in this chat"):
                await tools.browser_read({"tab_id": "url:current"})
        assert [c["action"] for c in deck.commands] == ["tabs"] * 3
        assert set(deck.tabs) == {"url:theirs"}
    finally:
        await second.shutdown()


@pytest.mark.asyncio
async def test_embedded_profile_record_is_not_a_request_for_a_persistent_login(tmp_path):
    deck = Deck()
    deck.add("chat-a", "url:mine")
    deck.tabs["url:mine"]["storage_scope"] = "chat_until_quit"
    fabric, binding = setup(tmp_path, deck)
    try:
        with chat_context(fabric, binding):
            options = {"kind": "embedded", "persistent_profile": False}
            _, session = await tools._ensure_session(options)
            assert (await tools._ensure_session(options))[1].session_id == session.session_id
            with pytest.raises(tools.ToolError, match="temporary site data"):
                await tools._ensure_session({**options, "persistent_profile": True})
            with pytest.raises(tools.ToolError, match="conflicts"):
                await tools._ensure_session({"session_id": session.session_id, "persistent_profile": True})
    finally:
        await fabric.shutdown()


@pytest.mark.asyncio
async def test_external_selection_after_mention_preserves_tabs_and_chat_binding(tmp_path):
    from test_browser_fabric_phase4 import FakeBrowserAdapter

    deck = Deck()
    deck.add("chat-a", "url:mine")
    deck.add("chat-b", "url:theirs")
    fabric, binding = setup(tmp_path, deck)
    real_factory = fabric._adapter_factory
    fabric._adapter_factory = lambda kind, *rest: (
        FakeBrowserAdapter() if kind == "managed" else real_factory(kind, *rest)
    )
    try:
        prefs = fabric.preferences
        await prefs.set_selection("chat", "chat-a", {"mode": "managed"}, 0)
        with chat_context(fabric, binding):
            await tools.browser_read({"tab_id": "url:mine"})
            _, external = await tools._ensure_session({})
            assert external.kind == "managed" and set(deck.tabs) == {"url:mine", "url:theirs"}
            await prefs.set_selection("chat", "chat-a", {"mode": "embedded"}, 1)
            state = await prefs.refresh_state("chat-a")
            assert state["state"] == "ready"
            foreign = await fabric.open_session(kind="embedded", scope=WorkScope(chat_id="chat-b"))
            binding.fabric_session_id = foreign.session_id
            _, own = await tools._ensure_session({})
            assert own.session_id == state["browser_session_id"] != foreign.session_id
            assert not any(c["action"] in {"close_page", "new_page", "navigate"} for c in deck.commands)
    finally:
        await fabric.shutdown()

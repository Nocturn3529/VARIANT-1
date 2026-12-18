"""Exercise agent page ownership and input receipts with a local scripted browser."""

import json
import sqlite3
from contextlib import closing

import pytest

from tests.test_rust_host import (
    BINARY, browser_reply, finish, frame, native_session, provider, register_browser, running, submit,
    worker_reply,
)
from tests.test_rust_host_elements import BUTTON, FIELD
from tests.test_rust_host_media import PNG

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")
FIRST = "url:agent"
OTHER = "url:viewer"


def drive(browser, chat, visible, *, change_after_first=False, corrupt=None):
    pages = {
        tab: dict(tab_id=tab, owner_chat_id=chat, active=tab == visible, shown=tab == visible,
                  title=tab, url=f"https://fixture.invalid/{i}", document_epoch=12)
        for i, tab in enumerate((FIRST, OTHER))
    }
    actions = []
    for _ in range(50):
        envelope = frame(browser, "browser:host:command")
        cmd = envelope["command"]
        assert cmd["owner_chat_id"] == chat and cmd["run_id"]
        name = cmd["action"]
        if name == "cleanup_run":
            return actions
        if name == "tabs":
            browser_reply(browser, envelope, tabs=list(pages.values()))
            if change_after_first:
                for tab, row in pages.items():
                    row.update(active=tab == OTHER, shown=tab == OTHER)
                change_after_first = False
            continue
        tab = cmd["tab_id"]
        row = pages[tab]
        actions.append((name, tab))
        if name == "read":
            elements = [BUTTON, FIELD] if row["document_epoch"] == 12 else []
            browser_reply(browser, envelope, state=row, text=tab, elements=elements)
        elif name == "screenshot":
            browser_reply(browser, envelope, state=row, image=PNG, image_width=1, image_height=1)
        elif name == "navigate":
            row.update(url=cmd["url"], document_epoch=13)
            browser_reply(browser, envelope, state=row)
        elif name == "activate_page":
            assert cmd["visible"] is True
            for item, page in pages.items():
                page.update(active=item == tab, shown=item == tab)
            browser_reply(browser, envelope, target=row, shown=True)
        elif name == "close_page":
            pages.pop(tab)
            browser_reply(browser, envelope, closed=[tab], tabs=list(pages.values()))
        else:
            assert name in ("click", "keys")
            assert cmd["document_epoch"] == 12
            receipt = {key: cmd[key] for key in ("action", "owner_chat_id", "tab_id", "target", "document_epoch")}
            row.update(document_epoch=13, url="https://fixture.invalid/arrived")
            result = dict(state=row, target=row, navigated=True, input_sent=True, input_receipt=receipt)
            if corrupt in receipt:
                receipt[corrupt] = "different"
            elif corrupt == "state":
                result["state"] = dict(row, tab_id=OTHER)
            elif corrupt:
                result.pop(corrupt)
            browser_reply(browser, envelope, **result)
    pytest.fail("unexpected replay")


def run(ws, browser, chat, provider, key, code, visible=FIRST, **parameters):
    provider.tool = lambda prompt: {"category": "explore", "code": code} if prompt == "synthetic tab interaction" else None
    submit(ws, chat, key, "synthetic tab interaction")
    actions = drive(browser, chat, visible, **parameters)
    finish(ws, chat, key)
    result = json.loads(next(msg["content"] for msg in reversed(provider.calls[-1]["messages"]) if msg["role"] == "tool"))
    assert result["status"] == "ok", result["text"]
    return actions


def test_operator_tab_switch_cannot_redirect_implicit_reads_captures_or_navigation(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as browser:
        chat = native_session(ws)
        register_browser(browser)
        steps = run(ws, browser, chat, provider, "first", """
agent = browser.tabs()['current']
assert agent.id == 'url:agent'
tabs = browser.tabs()
other = tabs['active']
assert tabs['current'].id == agent.id != other.id == 'url:viewer'
assert tabs['session'].metadata['current_target_id'] == agent.id
assert browser.read().text == agent.id
browser.screenshot()
assert browser.navigate("https://fixture.invalid/path").text == agent.id
""", change_after_first=True)
        assert steps == [(action, FIRST) for action in ("read", "screenshot", "navigate", "read")]
        steps = run(ws, browser, chat, provider, "second", """
assert browser.read().text == agent.id
selected = other.navigate(action="select")
assert selected.id == other.id
agent.show()
tabs = browser.tabs()
assert tabs['active'].id == agent.id
assert tabs['current'].id == other.id
assert browser.read().text == other.id
other.close()
try:
    other.observe()
except Exception:
    pass
else:
    raise AssertionError('closed explicit page was retargeted')
assert browser.read().text == agent.id
""", visible=OTHER)
        assert steps == [("read", FIRST), ("activate_page", FIRST), ("read", OTHER),
                         ("close_page", OTHER), ("read", FIRST)]


@pytest.mark.parametrize("action", ["click", "keys"])
def test_navigation_receipt_confirms_only_the_original_input_and_expires_old_handles(tmp_path, provider, action):
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as browser:
        chat = native_session(ws)
        register_browser(browser)
        steps = run(ws, browser, chat, provider, "redirect", f"""
view = browser.read()
action = {action!r}
moved = view.elements[0].click() if action == "click" else view.elements[1].keys("Enter")
assert moved.navigated and moved.result["navigated"] and moved.target_id == view.target_id
assert moved.page.metadata["document_epoch"] == 13
try:
    view.elements[0].click()
except Exception:
    pass
else:
    raise AssertionError('old element still active')
assert browser.read().url.endswith('/arrived')
""")
        assert steps == [("read", FIRST), (action, FIRST), ("read", FIRST)]


@pytest.mark.parametrize("corrupt", ["action", "owner_chat_id", "tab_id", "target", "document_epoch",
                                     "state", "input_sent", "navigated", "input_receipt"])
def test_uncorroborated_navigation_stays_uncertain_without_replaying(tmp_path, provider, corrupt):
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as browser:
        chat = native_session(ws)
        register_browser(browser)
        steps = run(ws, browser, chat, provider, "corrupt", """
try:
    browser.read().elements[0].click()
except Exception:
    print("unconfirmed")
else:
    raise AssertionError('unverified navigation')
""", corrupt=corrupt)
        assert steps == [("read", FIRST), ("click", FIRST)]
        assert "unconfirmed" in worker_reply(provider)["text"]
    db = tmp_path / "data/astb/kernel-tool-receipts.sqlite3"
    with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as store:
        errors = store.execute(
            "SELECT status FROM kernel_tool_admission JOIN kernel_tool_outcome USING(id) "
            "WHERE chat_id=? AND status!='ok'", (chat,),
        ).fetchall()
        assert errors == [("unknown_effect",)]

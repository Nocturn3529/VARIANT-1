"""Browser aliases through CPython, a disposable Rust host and a scripted Deck."""

from contextlib import closing
import json
import sqlite3

import pytest

from tests.test_rust_host import (
    BINARY, browser_reply, finish, frame, native_session, provider, register_browser, running, submit,
)
from tests.test_rust_host_elements import BUTTON, FIELD, PRIVATE
from tests.test_rust_host_media import PNG


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
TAB = "url:scope:1"
URL = "https://fixture.invalid/next"


def serve(browser, chat, problem):
    page = dict(tab_id=TAB, owner_chat_id=chat, active=False, shown=False, document_epoch=12,
                url="https://fixture.invalid/start", title="Fixture")
    active = dict(page, tab_id="url:other", active=True, shown=True, title="Other")
    commands, ids = [], set()
    for _ in range(48):
        envelope = frame(browser, "browser:host:command")
        assert envelope["id"] not in ids
        ids.add(envelope["id"])
        command = envelope["command"]
        assert command["owner_chat_id"] == chat and command["run_id"]
        action = command["action"]
        if action == "cleanup_run":
            return commands
        if action == "tabs":
            browser_reply(browser, envelope, tabs=[active, page])
            continue
        assert command["tab_id"] == TAB
        commands.append(command)
        if action == "read":
            if problem == "bad_followup" and page["url"] == URL:
                browser_reply(browser, envelope, state=active, text=PRIVATE, elements=[])
                continue
            text = "Arrived" if page["url"] == URL else "αβγδεζη"
            elements = [dict(FIELD, value=PRIVATE), BUTTON][:command.get("max_elements", 2)]
            browser_reply(browser, envelope, state=page, text=text, elements=elements, echoed=PRIVATE)
        elif action == "screenshot":
            browser_reply(browser, envelope, state=page, image=PNG, image_width=1, image_height=1)
        elif action == "navigate":
            assert command["url"] == URL
            page.update(url=URL, document_epoch=13)
            browser_reply(browser, envelope, state=active if problem == "wrong_tab" else page)
        elif action == "close_page":
            browser_reply(browser, envelope, tabs=[active, page])
        elif action == "mark_page":
            browser_reply(browser, envelope, target=dict(page, owner_chat_id="foreign"), marked=True)
        else:
            assert action in ("click", "fill")
            assert command["target"] == (BUTTON if action == "click" else FIELD)["ref"]
            assert command["document_epoch"] == 12
            if problem in ("refused", "unconfirmed", "input_sent", "wrong_action"):
                code = "FILL_UNCONFIRMED" if problem == "unconfirmed" else "FILL_NOT_EDITABLE"
                extra = {"input_sent": True} if problem == "input_sent" else {}
                browser_reply(browser, envelope, ok=False, code=code, phase="fill", error=PRIVATE, **extra)
            elif problem == "contradiction":
                browser_reply(browser, envelope, state=page, target=active)
            elif problem == "changed":
                browser_reply(browser, envelope, state=dict(page, document_epoch=13))
            elif problem == "missing":
                browser_reply(browser, envelope, echoed=PRIVATE)
            else:
                browser_reply(browser, envelope, state=page, echoed=PRIVATE)
    pytest.fail("browser commands never settled")


def run_cell(tmp_path, provider, code, problem=None):
    provider.tool = lambda prompt: {"category": "explore", "code": code} if prompt == "aliases" else None
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as browser:
        chat = native_session(ws)
        register_browser(browser)
        submit(ws, chat, "aliases", "aliases")
        commands = serve(browser, chat, problem)
        finish(ws, chat, "aliases")
        tool, = (msg for msg in provider.calls[-1]["messages"] if msg["role"] == "tool")
        reply = json.loads(tool["content"])
        assert reply["status"] == "ok", reply["text"]
        assert PRIVATE not in json.dumps(provider.calls, ensure_ascii=False)
        host.shutdown()
        assert PRIVATE not in host.log.read_text(errors="replace")
    receipts = tmp_path / "data" / "astb" / "kernel-tool-receipts.sqlite3"
    with closing(sqlite3.connect(receipts.as_uri() + "?mode=ro", uri=True)) as db:
        errors = db.execute(
            "SELECT status FROM kernel_tool_admission JOIN kernel_tool_outcome USING(id) "
            "WHERE chat_id=? AND status != 'ok'", (chat,),
        ).fetchall()
    return reply["text"].strip(), commands, [row[0] for row in errors]


def test_aliases_keep_the_selected_handle_and_follow_navigation_on_that_tab(tmp_path, provider):
    output, commands, errors = run_cell(tmp_path, provider, """
pages = browser.tabs()
page = next(p for p in pages["items"] if p.id == "url:scope:1")
assert pages["active"].id != page.id
sid = page.session.id
view = browser.read(target_id=page, session_id=sid, max_chars=5, max_elements=2)
assert view.session_id == sid and view.target_id == view.page.id == page.id
assert view.browser_kind == view.browser_mode == "embedded"
assert view.surface == "VARIANT-1 in-app browser"
assert view.snapshot["title"] == "Fixture"
assert view.snapshot["text_excerpt"] == view.text == view.page.text == "αβγδε"
assert "elements=2" in repr(view) and "αβγδε" in repr(view)
field = view.find_elements(role="textbox")[0]
assert field is view.elements[0]
assert view.element_refs[0]["backend_ref"] == field.metadata["backend_ref"]
assert "value" not in view.snapshot["elements"][0] and "_dispatch" not in repr(view.snapshot)
first = browser.fill(target=field, text="first")
assert first.result["action"] == first.action == "fill" and first.target_id == page.id
again = browser.read(target_id=page.id, session_id=sid, max_elements=2)
assert page.fill(again.elements[0], "second").action == "fill"
assert browser.click(target=again.elements[1]).action == "click"
arrived = browser.navigate("https://fixture.invalid/next", target_id=page, session_id=sid,
                           kind="embedded", max_chars=4, max_elements=0)
assert arrived.page.id == page.id and arrived.session_id == sid
assert arrived.snapshot["document_epoch"] == 13
assert arrived.snapshot["elements"] == arrived.elements == []
assert arrived.text == "Arri"
shot = browser.screenshot(target_id=page.id, session_id=sid)
assert shot.image_width == shot.image_height == 1 and shot.action == "screenshot"
print("verified")
""")
    assert output == "verified" and errors == []
    assert [c["action"] for c in commands] == [
        "read", "fill", "read", "fill", "click", "navigate", "read", "screenshot",
    ]
    assert [c["text"] for c in commands if c["action"] == "fill"] == ["first", "second"]
    assert commands[0]["max_chars"] == 5 and commands[0]["max_elements"] == 2
    assert commands[-2]["max_chars"] == 4 and commands[-2]["max_elements"] == 0
    assert json.dumps(provider.calls).count(PNG) == 1


def test_aliases_refuse_cross_tab_stale_and_conflicting_bindings_before_effect(tmp_path, provider):
    output, commands, errors = run_cell(tmp_path, provider, """
v = browser.read(target_id="url:scope:1")
p, old = v.page, v.elements[0]
other = browser.tabs()["active"]
current = browser.read(target_id=p, session_id=v.session.id).elements[0]
for attempt in (
    lambda: browser.fill(target=old, text="stale"),
    lambda: other.fill(current, "different tab"),
    lambda: browser.click(target=current),
    lambda: browser.fill(target=dict(current.identity, revision=current.revision + 1), text="forged"),
    lambda: browser.read(target_id=dict(p.identity, generation=p.generation + 1)),
    lambda: browser.read(target_id=p, tab_id=other.id),
    lambda: browser.screenshot(target_id=p, session_id="builtin:foreign"),
    lambda: browser.navigate("https://fixture.invalid/next", target_id=p, kind="managed"),
):
    try:
        attempt()
    except Exception:
        print("refused")
    else:
        raise AssertionError("misbound browser operation was accepted")
""")
    assert output.split() == ["refused"] * 8
    assert [c["action"] for c in commands] == ["read", "read"]
    assert "unknown_effect" not in errors


@pytest.mark.parametrize(("problem", "call", "action"), [
    ("wrong_tab", 'browser.navigate("https://fixture.invalid/next", target_id=v.page.id)', "navigate"),
    ("bad_followup", 'browser.navigate("https://fixture.invalid/next", target_id=v.page)', "navigate"),
    ("still_open", "v.page.close()", "close_page"),
    ("foreign", 'v.page.mark("handoff")', "mark_page"),
    ("missing", "browser.click(target=v.elements[1])", "click"),
    ("changed", "browser.click(target=v.elements[1])", "click"),
    ("contradiction", "browser.click(target=v.elements[1])", "click"),
    ("wrong_action", "browser.click(target=v.elements[1])", "click"),
    ("refused", 'browser.fill(target=v.elements[0], text="edit")', "fill"),
    ("input_sent", 'browser.fill(target=v.elements[0], text="edit")', "fill"),
    ("unconfirmed", 'v.page.fill(v.elements[0], "edit")', "fill"),
])
def test_uncertain_aliases_are_never_replayed_and_refusal_stays_failed(tmp_path, provider, problem, call, action):
    output, commands, errors = run_cell(tmp_path, provider, f"""
v = browser.read(target_id="url:scope:1")
try:
    {call}
except Exception as exc:
    print(exc.receipt["status"], str(exc))
else:
    raise AssertionError("unconfirmed browser action was accepted")
""", problem)
    status = "failed" if problem == "refused" else "unknown_effect"
    assert errors == [status] and output.startswith(status + " ")
    expected = ["read", action] + (["read"] if problem == "bad_followup" else [])
    assert [c["action"] for c in commands] == expected
    if problem == "refused":
        assert "not editable" in output.lower()

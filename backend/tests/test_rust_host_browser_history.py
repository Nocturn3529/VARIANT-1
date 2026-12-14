"""Browser operations through real CPython cells and a scripted, offline Deck."""

from contextlib import closing
import json
import re
import sqlite3

import pytest

from tests.test_rust_host import (
    BINARY, browser_reply, finish, frame, native_session, provider, register_browser,
    running, submit, worker_reply,
)
from tests.test_rust_host_browser_settings import select
from tests.test_rust_host_deletion import delete
from tests.test_rust_host_elements import FIELD, PRIVATE


pytestmark = pytest.mark.skipif(not BINARY, reason="requires a Rust host")
TAB = "url:9611389c-6610-42e9-95ab-fa91658d64d2"
JOURNAL = "data/browser/operations/journal.sqlite3"
KEY = "opaque-client-key-610"
ACT = f'browser.navigate("https://fixture.invalid/?q=sensitive-query", idempotency_key="{KEY}")'


def serve(sock, chat, fault=None):
    tab = dict(owner_chat_id=chat, tab_id=TAB, document_epoch=12, active=True,
               title=PRIVATE, url="https://fixture.invalid/form")
    commands = []
    for _ in range(36):
        message = frame(sock, "browser:host:command")
        cmd = message["command"]
        assert cmd["owner_chat_id"] == chat and cmd["run_id"]
        action = cmd["action"]
        if action == "cleanup_run":
            return commands
        if action == "tabs":
            browser_reply(sock, message, tabs=[tab])
            continue
        assert cmd["tab_id"] == TAB
        assert KEY not in json.dumps(cmd)
        if action != "read" or not commands or commands[-1]["action"] != "navigate":
            assert re.fullmatch(r"browserop_[0-9a-f]{32}", cmd["operation_id"])
        commands.append(cmd)
        if action == "read":
            browser_reply(sock, message, state=tab, text="<html>private-dom</html>",
                          elements=[dict(FIELD, value=PRIVATE)] if tab["document_epoch"] == 12 else [])
        elif action == "fill":
            assert cmd["target"] == FIELD["ref"] and cmd["document_epoch"] == 12
            if fault in ("refusal", "ambiguous"):
                browser_reply(sock, message, ok=False, phase="fill", code="FILL_NOT_EDITABLE",
                              input_sent=fault == "ambiguous", error=PRIVATE)
            else:
                browser_reply(sock, message, state=tab, echoed=PRIVATE)
        else:
            assert action == "navigate"
            if fault == "disconnect":
                sock.close()
                return commands
            tab.update(url=cmd["url"], document_epoch=13)
            browser_reply(sock, message, state=tab)
    pytest.fail("browser request was replayed")


def run(ws, browser, chat, provider, ticket, code, *, fault=None):
    provider.tool = {"category": "explore", "code": code}
    submit(ws, chat, ticket, "journal-private-prompt")
    commands = serve(browser, chat, fault)
    finish(ws, chat, ticket)
    reply = worker_reply(provider)
    assert reply["status"] == "ok", reply["text"]
    return reply["text"].strip(), commands


def check_private(profile):
    database = profile / JOURNAL
    assert database.is_file()
    for path in database.parent.glob("journal.sqlite3*"):
        contents = path.read_bytes()
        for marker in (PRIVATE, KEY, "journal-private-prompt", "sensitive-query",
                       "typed-private-value", "private-dom", "fixture.invalid"):
            assert marker.encode() not in contents


def test_browser_history_tracks_one_effect_and_only_safe_metadata(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as browser:
        chat = native_session(ws)
        register_browser(browser)
        output, commands = run(ws, browser, chat, provider, "submit", f"""
initial = browser.read()
s = initial.session
field = initial.elements[0]
changed = browser.fill(field, "typed-private-value", idempotency_key="{KEY}")
assert changed.operation_id == changed.result["operation_id"]
retry = browser.fill(field, "typed-private-value", idempotency_key="{KEY}")
assert retry["replayed"] and retry["operation_id"] == changed.operation_id
try:
    browser.fill(field, "changed", idempotency_key="{KEY}")
except Exception as exc:
    assert "idempotency key" in str(exc)
else:
    raise AssertionError("changed payload accepted")
operations = s.history("operations")
assert [o["operation_id"] for o in operations] == [changed.operation_id, initial.operation_id]
op = operations[0]
assert op["schema"] == "variant1.browser-operation.v1"
assert op["before"]["generation"] == s.generation and op["before"]["document_epoch"] == 12
assert op["before"]["observation_revision"] == field.revision
assert op["state"] == "committed" and op["kind"] == "fill"
assert op["target_id"] == initial.page.id and op["session_id"] == s.id
assert op["scope"]["chat_id"] == "{chat}" and op["idempotency_key"] is None
assert s.history("operations", operation_id=changed.operation_id) == [op]
events = await s.history.async_("events", limit=1)
assert len(events) == 1 and events[0]["payload"]["operation_id"] == initial.operation_id
after = s.history("events", after_sequence=events[0]["sequence"])
assert len(after) == 1 and after[0]["kind"] == "operation.committed"
assert after[0]["payload"]["operation_id"] == changed.operation_id
assert not s.history("events", after_sequence=after[0]["sequence"])
print(initial.operation_id, changed.operation_id)
""")
        assert [row["action"] for row in commands] == ["read", "fill"]
        assert output.split() == [row["operation_id"] for row in commands]
        host.shutdown()
    check_private(tmp_path)


@pytest.mark.parametrize(("fault", "expected"), [("refusal", "failed"), ("ambiguous", "unknown_effect")])
def test_error_state_matches_durable_tool_receipt_without_retry(tmp_path, provider, fault, expected):
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as browser:
        chat = native_session(ws)
        register_browser(browser)
        output, commands = run(ws, browser, chat, provider, fault, f"""
v = browser.read()
for _ in range(2):
    try:
        v.elements[0].fill("typed-private-value", idempotency_key="{KEY}")
    except Exception as exc:
        assert exc.receipt["status"] == "{expected}"
    else:
        raise AssertionError("missing action failure")
ops = v.session.history("operations")
assert len(ops) == 2 and ops[0]["state"] == "{expected}"
assert "{PRIVATE}" not in str(ops)
print(ops[0]["operation_id"])
""", fault=fault)
        assert [row["action"] for row in commands] == ["read", "fill"]
        assert commands[-1]["operation_id"] == output
        host.shutdown()
    path = tmp_path / "data/astb/kernel-tool-receipts.sqlite3"
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
        rows = db.execute("SELECT status,metadata FROM kernel_tool_outcome WHERE status!='ok'").fetchall()
    assert len(rows) == 2 and all(status == expected for status, _ in rows)
    assert all(json.loads(meta)["operation_id"] == output for _, meta in rows)
    assert {json.loads(meta)["replayed"] for _, meta in rows} == {False, True}
    check_private(tmp_path)


def test_lost_operation_is_visible_after_reconnect_and_blocked_after_restart(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        with host.ws() as browser:
            register_browser(browser)
            output, commands = run(ws, browser, chat, provider, "lost", f"""
try:
    {ACT}
except Exception as exc:
    print(exc.receipt["status"])
""", fault="disconnect")
            assert output == "unknown_effect" and len(commands) == 1
            operation = commands[0]["operation_id"]
        inspect = f"""
s = browser.tabs()["session"]
entries = s.history("operations", operation_id="{operation}")
assert len(entries) == 1 and entries[0]["state"] == "unknown_effect"
try:
    {ACT}
except Exception:
    print("blocked")
"""
        with host.ws() as browser:
            register_browser(browser)
            assert run(ws, browser, chat, provider, "reconnect", inspect) == ("blocked", [])
        host.shutdown()
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as browser:
        assert native_session(ws) == chat
        register_browser(browser)
        assert run(ws, browser, chat, provider, "restart", inspect) == ("blocked", [])
        host.shutdown()
    check_private(tmp_path)


def test_selection_changes_hide_records_and_deletion_only_retires_one_chat(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as browser:
        first = native_session(ws)
        register_browser(browser)
        new = f"""
assert not browser.tabs()["session"].history("operations")
print({ACT}.operation_id)
"""
        original, sent = run(ws, browser, first, provider, "first", new)
        assert [cmd["action"] for cmd in sent] == ["navigate", "read"]
        assert original == sent[0]["operation_id"]
        assert select(ws, "restrict", 0, {"mode": "embedded", "evaluate_enabled": False}, first)["ok"]
        assert run(ws, browser, first, provider, "restricted", f"""
assert not browser.tabs()["session"].history("events")
try:
    {ACT}
except Exception:
    print("blocked")
""") == ("blocked", [])
        ws.send('{"type":"chat:session:new","request_id":"other"}')
        second = frame(ws, "chat:session")["session"]["id"]
        other, sent = run(ws, browser, second, provider, "other", new)
        assert other == sent[0]["operation_id"] and other != original
        assert not delete(ws, first)["cleanup_pending"]
        host.shutdown()
    with closing(sqlite3.connect((tmp_path / JOURNAL).as_uri() + "?mode=ro", uri=True)) as db:
        for table in ("operations", "events"):
            assert db.execute(f"SELECT id FROM {table}").fetchall() == [(other,)]
        assert db.execute("SELECT count(*) FROM retired").fetchone()[0] == 1
    check_private(tmp_path)


def test_lost_journal_key_disables_only_browser_dispatch(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as browser:
        chat = native_session(ws)
        register_browser(browser)
        run(ws, browser, chat, provider, "one", "print(browser.read().operation_id)")
        host.shutdown()
    secret = (tmp_path / JOURNAL).with_name("profile.key")
    secret.unlink()
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as browser:
        assert native_session(ws) == chat
        register_browser(browser)
        provider.tool = {"category": "explore", "code": """
try:
    browser.read()
except Exception:
    print("blocked")
"""}
        submit(ws, chat, "blocked", "local")
        finish(ws, chat, "blocked")
        assert worker_reply(provider)["text"].strip() == "blocked"
        assert not secret.exists()
        host.shutdown()

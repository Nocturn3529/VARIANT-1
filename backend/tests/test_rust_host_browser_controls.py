"""Optional browser controls negotiated by a scripted main window."""

import json

import pytest

from tests.test_rust_host import (
    BINARY, browser_reply, finish, frame, native_session, provider, register_browser, running,
    submit, worker_reply,
)
from tests.test_rust_host_elements import PRIVATE


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
ACTIONS = ["wait", "select", "back", "forward", "reload"]
TAB = "url:controls:1"


def register(sock, actions, request="controls", error=None):
    sock.send(json.dumps({"type": "browser:host:register", "request_id": request,
                          "page_actions": actions, "selection_recovery": True}))
    if error:
        frame(sock, "error", request_id=request, error=error)
    else:
        reply = frame(sock, "browser:host:registered", request_id=request, available=True)
        assert sorted(reply["page_actions"]) == sorted(actions)


def serve(sock, chat, fault=None):
    tab = dict(tab_id=TAB, owner_chat_id=chat, document_epoch=12, active=False,
               title="Form", url="https://fixture.invalid/form")
    other = dict(tab, tab_id="url:other", active=True)
    commands = []
    for _ in range(40):
        envelope = frame(sock, "browser:host:command")
        cmd = envelope["command"]
        assert cmd["owner_chat_id"] == chat and cmd["run_id"]
        action = cmd["action"]
        if action == "cleanup_run":
            return commands
        if action == "tabs":
            browser_reply(sock, envelope, tabs=[other, tab])
            continue
        assert cmd["tab_id"] == TAB
        epoch = tab["document_epoch"]
        if action == "read":
            option = dict(ref=f"b{epoch}-1", role="combobox", name="Color", actions=["select"],
                          input_type="", disabled=False, value=PRIVATE)
            browser_reply(sock, envelope, state=tab, text="Options", elements=[
                option, dict(option, ref=f"b{epoch}-2", actions=["click"]),
                dict(option, ref=f"b{epoch}-3", disabled=True),
            ])
            continue
        assert cmd["document_epoch"] == epoch
        commands.append(cmd)
        if action == "wait":
            assert cmd["condition"] == "element" and cmd["selector"] == "#color"
            if fault == "timeout":
                browser_reply(sock, envelope, ok=False, code="WAIT_TIMEOUT", phase="wait", error=PRIVATE)
            else:
                state = dict(tab, document_epoch=epoch + 1) if fault == "stale_wait" else tab
                value = {"condition": "element", "state": "hidden" if fault == "wrong_state" else cmd["state"]}
                browser_reply(sock, envelope, state=state, value=value)
        elif action == "select":
            assert cmd["target"] == f"b{epoch}-1"
            if fault == "lost":
                sock.close()
                return commands
            if fault in ("refused", "sent"):
                browser_reply(sock, envelope, ok=False, code="INVALID_SELECT_OPTION", phase="select",
                              error=PRIVATE, input_sent=fault == "sent")
            else:
                state = other if fault == "wrong_tab" else tab
                if fault == "stale_selection":
                    state = dict(tab, document_epoch=epoch + 1)
                value = [PRIVATE, 2] if fault == "bad_value" else cmd["values"]
                if fault == "partial":
                    value = value[:1]
                browser_reply(sock, envelope, state=state, value=value)
        else:
            assert action in ("back", "forward", "reload")
            navigated = action != "back"
            if navigated:
                tab["document_epoch"] += 1
            payload = {"state": dict(tab), "navigated": 1 if fault == "bad_flag" else navigated}
            if fault == "missing_epoch":
                del payload["state"]["document_epoch"]
            elif fault == "zero_epoch":
                payload["state"]["document_epoch"] = 0
            elif fault == "changed_noop":
                payload["state"]["document_epoch"] = epoch + 1
            elif fault == "other_tab":
                payload["state"] = other
            elif fault == "mixed_history":
                payload["target"] = tab
                payload["state"] = dict(tab, document_epoch=epoch)
            elif fault == "missing_state":
                payload["target"] = payload.pop("state")
            browser_reply(sock, envelope, **payload)
    pytest.fail("unexpected browser control replay")


def cell(ws, browser, chat, provider, code, *, ticket="test", fault=None):
    provider.tool = {"category": "explore", "code": code}
    submit(ws, chat, ticket, "control test")
    commands = serve(browser, chat, fault)
    finish(ws, chat, ticket)
    reply = worker_reply(provider)
    assert reply["status"] == "ok", reply["text"]
    assert PRIVATE not in json.dumps(provider.calls, ensure_ascii=False)
    return reply["text"].strip(), commands


def test_legacy_registration_and_reconnecting_owner_do_not_share_browser_controls(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        with host.ws() as first:
            assert "page_actions" not in register_browser(first)
            register(first, [], "empty")
            output, commands = cell(ws, first, chat, provider, """
original = browser.read(target_id="url:controls:1")
assert not any(hasattr(original.page, op) for op in ("wait", "select", "back", "forward", "reload"))
assert not hasattr(original.elements[0], "select")
assert "select" not in original.elements[0].metadata["actions"]
print("baseline")
""", ticket="legacy")
            assert output == "baseline" and not commands
        with host.ws() as second:
            frame(second, "hello")
            register(second, ["wait", "reload"])
            output, commands = cell(ws, second, chat, provider, """
v = browser.read(target_id="url:controls:1")
assert original.page.id == v.page.id and original.page.generation != v.page.generation
assert hasattr(v.page, "wait") and hasattr(v.page, "reload")
assert not any(hasattr(v.page, op) for op in ("back", "forward", "select"))
assert not hasattr(v.elements[0], "select")
try:
    v.page.navigate(action="back")
except Exception:
    print("unsupported")
else:
    raise AssertionError("unregistered history action dispatched")
try:
    original.page.observe()
except Exception:
    print("expired")
else:
    raise AssertionError("page survived browser owner replacement")
assert v.page.wait("#color").action == "wait"
""", ticket="partial")
            assert output.split() == ["unsupported", "expired"]
            assert [c["action"] for c in commands] == ["wait"]


def test_browser_registration_is_exact_and_immutable_for_one_connection(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as browser:
        chat = native_session(ws)
        frame(browser, "hello")
        invalid = [None, "wait", {"wait": True}, ["wait", True], ["wait", "wait"], ["wait", "unknown"]]
        for index, value in enumerate(invalid):
            register(browser, value, f"invalid-{index}", "invalid_browser_capabilities")
        register(browser, ["wait", "back"])
        register(browser, ["back", "wait"], "again")
        register(browser, ["select"], "replace", "browser_capabilities_changed")
        output, commands = cell(ws, browser, chat, provider, """
v = browser.read(target_id="url:controls:1")
assert not hasattr(v.elements[0], "select") and not hasattr(v.page, "select")
assert hasattr(v.page, "back") and v.page.wait("#color").action == "wait"
print("unchanged")
""")
        assert output == "unchanged" and [c["action"] for c in commands] == ["wait"]


def controls(tmp_path, provider, source, fault=None):
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as browser:
        chat = native_session(ws)
        frame(browser, "hello")
        register(browser, ACTIONS)
        init = 'v = browser.read(target_id="url:controls:1")\np, option, button, disabled = v.page, *v.elements\n'
        result = cell(ws, browser, chat, provider, init + source, fault=fault)
        host.shutdown()
        assert PRIVATE not in host.log.read_text(errors="replace")
        return result


def test_controls_use_owned_tab_observed_option_and_current_epoch(tmp_path, provider):
    output, commands = controls(tmp_path, provider, """
assert not hasattr(button, "select") and not hasattr(disabled, "select")
assert option.metadata["actions"] == ["select"]
assert p.wait("#color").value == {"condition": "element", "state": "visible"}
for state, delay in [("attached", 0), ("hidden", 40), ("detached", 20000)]:
    waited = await p.wait.async_(selector="#color", state=state, timeout_ms=delay)
    assert waited.action == "wait" and waited.value["state"] == state
    assert waited.result["value"] == waited.value
assert option.select("red").value == ["red"]
fresh = p.observe().elements[0]
changed = p.select(fresh, ["blue", "green"])
assert changed.action == "select" and changed.value == ["blue", "green"]
assert changed.result["value"] == changed.value
assert p.back().navigated is False
assert p.forward().navigated is True
assert p.reload().navigated is True
for action in ("back", "forward", "reload"):
    result = p.navigate(action=action)
    assert result.action == action and result.navigated == (action != "back")
    assert result.result["navigated"] is result.navigated
try:
    fresh.select(["red"])
except Exception:
    print("stale")
else:
    raise AssertionError("element survived a history change")
""")
    assert output == "stale"
    assert [c["action"] for c in commands] == ["wait"] * 4 + ["select"] * 2 + ["back", "forward", "reload"] * 2
    assert [(c["state"], c["timeout_ms"]) for c in commands[:4]] == [
        ("visible", 5000), ("attached", 0), ("hidden", 40), ("detached", 20000),
    ]
    assert [c["values"] for c in commands[4:6]] == [["red"], ["blue", "green"]]


def test_bad_wait_or_selection_arguments_cannot_dispatch(tmp_path, provider):
    output, commands = controls(tmp_path, provider, """
other = browser.tabs()["active"]
for attempt in (
    lambda: p.wait("  "),
    lambda: p.wait("#color", state="other"),
    lambda: p.wait("#color", timeout_ms=True),
    lambda: p.wait("#color", timeout_ms=-1),
    lambda: p.wait("#color", timeout_ms=20001),
    lambda: p.navigate("https://fixture.invalid/ambiguous", action="back"),
    lambda: p.navigate(action="unknown"),
    lambda: option.select(["red", 3]),
    lambda: p.select(button, ["red"]),
    lambda: p.select(disabled, ["red"]),
    lambda: other.select(option, ["red"]),
    lambda: p.select(dict(option.identity, revision=option.revision + 1), ["red"]),
):
    try:
        attempt()
    except Exception:
        print("refused")
    else:
        raise AssertionError("invalid browser input accepted")
""")
    assert output.split() == ["refused"] * 12 and not commands


@pytest.mark.parametrize(("fault", "action", "call", "expected"), [
    ("timeout", "wait", 'p.wait("#color")', "failed"),
    ("wrong_state", "wait", 'p.wait("#color")', "failed"),
    ("stale_wait", "wait", 'p.wait("#color")', "failed"),
    ("bad_flag", "reload", "p.reload()", "unknown_effect"),
    ("missing_epoch", "back", "p.back()", "unknown_effect"),
    ("zero_epoch", "forward", "p.forward()", "unknown_effect"),
    ("changed_noop", "back", "p.back()", "unknown_effect"),
    ("mixed_history", "forward", 'p.navigate(action="forward")', "unknown_effect"),
    ("other_tab", "reload", "p.reload()", "unknown_effect"),
    ("missing_state", "reload", "p.reload()", "unknown_effect"),
    ("refused", "select", 'option.select(["red"])', "failed"),
    ("sent", "select", 'p.select(option, ["red"])', "unknown_effect"),
    ("lost", "select", 'option.select(["red"])', "unknown_effect"),
    ("wrong_tab", "select", 'option.select(["red"])', "unknown_effect"),
    ("stale_selection", "select", 'option.select(["red"])', "unknown_effect"),
    ("partial", "select", 'option.select(["red", "blue"])', "unknown_effect"),
    ("bad_value", "select", 'p.select(option, ["red"])', "unknown_effect"),
])
def test_browser_control_receipts_never_replay(tmp_path, provider, fault, action, call, expected):
    output, commands = controls(tmp_path, provider, f"""
try:
    {call}
except Exception as exc:
    print(exc.receipt["status"])
else:
    raise AssertionError("invalid browser receipt accepted")
""", fault)
    assert output == expected
    assert [c["action"] for c in commands] == [action]

"""Document and input ownership with a synthetic browser and real CPython."""

import json

import pytest

from tests.host.test_host import (
    BINARY, browser_reply, finish, frame, native_session, provider, register_browser,
    running, submit, worker_reply,
)

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
PRIVATE = "temporary-Δ-secret"
FIELD = {"ref": "b12-1", "role": "textbox", "name": "Fixture", "actions": ["fill", "keys"],
         "input_type": "text", "disabled": False}
BUTTON = {"ref": "b12-2", "role": "button", "name": "Go", "actions": ["click"], "disabled": False}


def dispatch(browser, chat, *, problem=None):
    tab = {"tab_id": "url:scope:1", "owner_chat_id": chat, "document_epoch": 12, "active": True}
    sent = []
    for _ in range(22):
        envelope = frame(browser, "browser:host:command")
        command = envelope["command"]
        assert command["owner_chat_id"] == chat and command["run_id"]
        action = command["action"]
        if action == "cleanup_run":
            return sent
        if action == "tabs":
            browser_reply(browser, envelope, tabs=[tab])
            continue
        assert command["tab_id"] == tab["tab_id"]
        if action == "read":
            field = dict(FIELD, value=PRIVATE)
            if problem == "malformed":
                field["ref"] = "b12-00"
            if problem == "duplicate":
                field["ref"] = BUTTON["ref"]
            browser_reply(browser, envelope, state=tab, text="Local", elements=[
                field, BUTTON, dict(BUTTON, ref="b12-3", disabled=True),
            ])
            if problem == "navigation":
                tab["document_epoch"] = 13
            continue
        assert action in ("fill", "click", "keys")
        sent.append(action)
        assert command["target"] == ("b12-2" if action == "click" else "b12-1")
        assert command["document_epoch"] == 12
        if action == "fill":
            assert command["text"] == PRIVATE
        if action == "keys":
            assert command["keys"] == "Shift+Tab"
        if problem == "lost":
            browser.close()
            return sent
        if problem in ("denied", "uncertain"):
            code = "FILL_NOT_EDITABLE" if problem == "denied" else "FILL_UNCONFIRMED"
            browser_reply(browser, envelope, ok=False, code=code, phase="element", error=PRIVATE)
        else:
            receipt = dict(tab, document_epoch=13) if problem == "changed" else tab
            browser_reply(browser, envelope, state=receipt, echoed=PRIVATE)
    pytest.fail("unexpected browser replay")


def test_native_inputs_are_owned_and_use_only_the_current_observation(tmp_path, provider):
    provider.tool = {"category": "explore", "code": """
view = browser.read()
field, button, disabled = view.elements
assert field.metadata['backend_ref'] == 'b12-1'
assert field.metadata['name'] == 'Fixture' and 'value' not in field.metadata
assert not hasattr(disabled, 'click') and not hasattr(field, 'click')
field.fill('temporary-' + 'Δ-secret')
current = view.page.observe()
try:
    field.fill('revoked')
except Exception:
    print('stale')
else:
    raise AssertionError('superseded element was accepted')
await current.elements[0].keys.async_('Shift+Tab')
current.elements[1].click()
print('done')
"""}
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as browser:
        sid = native_session(ws)
        register_browser(browser)
        submit(ws, sid, "controls", "interact")
        effects = dispatch(browser, sid)
        finish(ws, sid, "controls")
        result = worker_reply(provider)
        assert result["status"] == "ok", result["text"]
        assert result["text"].split() == ["stale", "done"]
        assert effects == ["fill", "keys", "click"]
        assert PRIVATE not in json.dumps(provider.calls, ensure_ascii=False)
        host.shutdown()
        assert PRIVATE not in host.log.read_text(errors="replace")


@pytest.mark.parametrize("problem", ["malformed", "duplicate", "navigation", "denied", "uncertain", "changed", "lost"])
def test_rejected_or_ambiguous_input_never_replays_or_echoes_guest_data(tmp_path, provider, problem):
    provider.tool = {"category": "explore", "code": """
try:
    browser.read().elements[0].fill('temporary-' + 'Δ-secret')
except Exception as exc:
    print('rejected', str(exc))
else:
    raise AssertionError('unconfirmed input accepted')
"""}
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as browser:
        sid = native_session(ws)
        register_browser(browser)
        submit(ws, sid, "controls", "interact")
        effects = dispatch(browser, sid, problem=problem)
        finish(ws, sid, "controls")
        result = worker_reply(provider)
        assert effects == ([] if problem in ("malformed", "duplicate", "navigation") else ["fill"])
        assert "rejected" in result["text"]
        if problem in ("uncertain", "changed", "lost"):
            assert "unknown" in result["text"].lower()
        if problem == "denied":
            assert "not editable" in result["text"]
        assert PRIVATE not in json.dumps(provider.calls, ensure_ascii=False)
        host.shutdown()
        assert PRIVATE not in host.log.read_text(errors="replace")

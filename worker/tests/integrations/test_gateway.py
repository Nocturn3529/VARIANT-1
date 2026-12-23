"""Exercise the explicit messaging plugin route with one offline text exchange."""

import json
import time

import pytest

from tests.tools.test_extensions import command, install_fixture
from tests.host.test_host import BINARY, native_session, provider, running
from tests.host.test_credentials import selected
from tests.packaging.test_onboarding import refused


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
SWITCH = "VARIANT1_RUST_MESSAGING_PLUGINS"


def test_rejects_missing_gate_and_bad_grants_before_consumer_start(tmp_path, provider, selected):
    selected[SWITCH] = '[{}]'
    refused(tmp_path, b"messaging plugins require explicit messaging activation")
    selected["VARIANT1_RUST_MESSAGING"] = "1"
    selected[SWITCH] = '[]'
    refused(tmp_path, b"invalid messaging plugin grants")
    selected[SWITCH] = '[{"adapter":"missing","package_id":"local.missing","package_digest":"' + '1'*64 + '","contribution_id":"demo"}]'
    refused(tmp_path, b"messaging plugin unavailable")
    del selected[SWITCH]
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        host.shutdown()
    assert not provider.calls


@pytest.mark.parametrize("poll_delay", [0, 0.4])
def test_local_messaging_adapter_uses_separate_text_only_route_and_never_resends(tmp_path, provider, selected, poll_delay):
    package = "local.test-inbox"
    adapter = "fixture-inbox"
    folder = tmp_path / "source"
    folder.mkdir()
    replies = tmp_path / "deliveries"
    cursor = tmp_path / "resumed"
    (folder / "variant1.plugin.json").write_text(json.dumps({
        "schema_version": 2, "id": package, "name": "Offline", "version": "1.0.0",
        "entrypoints": {"python": {"module": "fixture"}},
        "contributes": {"messaging_adapters": [{
            "id": "inbox", "handler": "fixture:inbox", "adapter_name": adapter,
            "poll_interval_s": 0.25, "deadline_s": 5, "effect_class": "external_effect",
        }]},
    }))
    (folder / "fixture.py").write_text(f'''
from pathlib import Path
import json,os,time
target = Path({str(replies)!r})
resumed = Path({str(cursor)!r})

def inbox(arguments, context):
    assert context["surface"] == "messaging" and context["adapter"] == "fixture-inbox"
    assert not any(k.startswith("VARIANT1_RUST_") for k in os.environ)
    assert not arguments["credentials"] and not arguments["token"]
    if arguments["operation"] == "poll":
        if arguments["cursor"] != 0:
            resumed.write_text("cursor")
            time.sleep({poll_delay})
        msg = dict(user_id="u", conversation_id="room", message_id="m", text="! offline event")
        return dict(principal_id="one", cursor=1, messages=[msg, msg] if arguments["cursor"] == 0 else [])
    assert arguments["operation"] == "send_text"
    with target.open("a", encoding="utf-8") as out:
        out.write(json.dumps([arguments["conversation_id"], arguments["text"]])+"\\n")
    return dict(principal_id="one", conversation_id="room", message_id="sent", request_message_id="m")
''', encoding="utf-8")
    install_fixture(tmp_path, folder)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        installed, = command(ws, "list", "installed")
    grant = {"adapter": adapter, "package_id": package, "package_digest": installed["package_digest"], "contribution_id": "inbox"}
    (tmp_path / "config/messaging.json").write_text(json.dumps({
        "enabled": True, "adapters": {adapter: {"enabled": True, "allowed_users": ["u"], "prefix": "!"}},
    }))
    selected["VARIANT1_RUST_MESSAGING"] = "1"
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        active = native_session(ws)
        assert not provider.calls
        host.shutdown()
    selected[SWITCH] = json.dumps([grant])
    for _ in range(2):
        cursor.unlink(missing_ok=True)
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            assert native_session(ws) == active
            end = time.monotonic() + 10
            while (not replies.exists() or not cursor.exists()) and time.monotonic() < end:
                time.sleep(.05)
            assert replies.exists() and cursor.exists()
            assert [json.loads(row) for row in replies.read_text().splitlines()] == [["room", "Answer from test-A"]]
            assert len(provider.calls) == 1
            assert not provider.calls[0].get("tools")
            assert provider.calls[0]["messages"][-1]["content"] == "offline event"
            host.shutdown()

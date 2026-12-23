"""Offline checks with a disposable browser profile and a scoped desktop channel."""

import asyncio
import json
from pathlib import Path

import pytest

from browser_fabric import create_browser_fabric
from browser_fabric.store import BrowserFabricStore
from tests.test_browser_preferences import Adapter, open_chat
from tests.test_rust_host import (
    BINARY, browser_reply, frame, native_session, provider, running, submit,
)

pytestmark = pytest.mark.skipif(not BINARY, reason="requires a Rust host")


def request(ws, request_id, kind, **values):
    ws.send(json.dumps({"type": f"browser:{kind}", "request_id": request_id, **values}))


def select(ws, request_id, revision, selection, chat=None):
    request(ws, request_id, "selection:set", scope="chat" if chat else "default",
            **({"chat_id": chat} if chat else {}), expected_revision=revision, selection=selection)
    return frame(ws, "browser:selection:result", request_id=request_id)


def probe(ws, chat, ticket, *tabs):
    request(ws, ticket, "state:get", chat_id=chat)
    command = frame(ws, "browser:host:command")
    assert command["command"] == {"action": "tabs", "owner_chat_id": chat, "run_id": ""}
    browser_reply(ws, command, tabs=tabs)
    return frame(ws, "browser:state", request_id=ticket, chat_id=chat)


def register(ws):
    request(ws, "reg", "host:register")
    frame(ws, "browser:host:registered", request_id="reg", available=True)


def test_browser_status_probes_only_owned_inventory_even_on_command_connection(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        request(ws, "absent", "state:get", chat_id=chat)
        assert frame(ws, "browser:state", request_id="absent")["state"] == "idle"
        register(ws)
        assert probe(ws, chat, "empty")["state"] == "idle"
        owned = {"id": "url:owned", "active": True, "owner_chat_id": chat,
                 "url": "about:blank", "shown": False, "title": "untrusted title"}
        for key in ("one", "two"):
            state = probe(ws, chat, key, owned)
            assert (state["state"], state["revision"], state["selection_source"]) == ("ready", 0, "default")
            assert "untrusted title" not in json.dumps(state)
        for n, invalid in enumerate([[owned, owned], [dict(owned, owner_chat_id="wrong")],
                                     [dict(owned, tab_id="other")], [{"id": "unowned"}]]):
            assert probe(ws, chat, f"bad-{n}", *invalid)["state"] == "connection_failed"
        assert not (tmp_path / "data/browser/browser-fabric.sqlite3").exists()
        request(ws, "stale", "resolve", chat_id=chat, operation_id="old", action="retry")
        assert not frame(ws, "browser:resolve:result", request_id="stale")["ok"]


def test_browser_profile_preferences_are_versioned_scoped_and_python_readable(tmp_path):
    builtin = {"mode": "embedded"}
    restrictive = dict(builtin, evaluate_enabled=False)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        request(ws, "get", "settings:get")
        settings = frame(ws, "browser:settings", request_id="get")
        assert settings["default"] == {"selection": builtin, "revision": 0}
        assert settings["catalog"]["modes"][0] == "embedded"
        assert settings["catalog"]["external_confirmation_required"] is True
        assert set(settings["catalog"]["modes"]) <= {"embedded", "managed", "cloud", "cdp"}
        assert not select(ws, "unapproved", 0, {"mode": "managed", "headed": False}, chat)["ok"]
        assert select(ws, "new-default", 0, restrictive)["revision"] == 1
        assert select(ws, "old", 0, builtin)["error"]["code"] == "revision_conflict"
        assert select(ws, "mine", 0, builtin, chat)["revision"] == 1
        assert not select(ws, "bool", True, restrictive, chat)["ok"]
        assert not select(ws, "wrong-chat", 1, builtin, "other")["ok"]
        assert not select(ws, "private", 1, dict(builtin, record_sessions=True), chat)["ok"]
        assert not select(ws, "profile", 1, {"mode": "personal"}, chat)["ok"]
        with host.ws(f"&view_role=detached_chat&view_chat_id={chat}") as other:
            frame(other, "hello")
            assert not select(other, "detached", 1, builtin, chat)["ok"]
            assert not select(other, "default", 1, builtin)["ok"]
        request(ws, "reread", "state:get", chat_id=chat)
        state = frame(ws, "browser:state", request_id="reread")
        assert (state["selection"], state["revision"], state["selection_source"]) == (builtin, 1, "chat")
        ws.send('{"type":"chat:session:new","request_id":"new"}')
        second = frame(ws, "chat:session")["navigation"]["effective_id"]
        request(ws, "second", "state:get", chat_id=second)
        state = frame(ws, "browser:state", request_id="second")
        assert (state["selection"], state["revision"], state["selection_source"]) == (restrictive, 0, "default")
    store = BrowserFabricStore(data_dir=str(tmp_path / "data"))
    assert store.browser_preference(chat)["selection"] == builtin
    assert store.browser_preference("@default")["selection"] == restrictive
    store.update_browser_preference(second, selection={"mode": "cdp", "cdp_url": "http://localhost:9/private-sentinel"})
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == second
        register(ws)
        request(ws, "external", "state:get", chat_id=second)
        external = frame(ws, "browser:state", request_id="external")
        assert external["state"] == "selection_required" and external["selection"]["mode"] == "cdp"
        assert "private-sentinel" not in json.dumps(external)
        assert select(ws, "choose", external["revision"], builtin, second)["ok"]
        assert probe(ws, second, "closed")["state"] == "idle"


def test_native_lists_only_recordings_of_the_requested_owner(tmp_path):
    from types import SimpleNamespace
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
    owner = SimpleNamespace(launches=0, locked=False, closes=0)
    fabric = create_browser_fabric(data_dir=str(tmp_path / "data"), adapter_factory=lambda *a: Adapter(owner))

    async def seed():
        try:
            for sid, name in [(chat, "owner.webm"), ("someone-else", "foreign.webm")]:
                session = await open_chat(fabric, sid)
                root = Path(fabric.store.get_profile(session.profile_id).user_data_dir) / "recordings" / session.session_id
                root.mkdir(parents=True, exist_ok=True)
                (root / name).write_bytes(b"123")
                (root / "untitled.tmp").write_bytes(b"abcd")
                try:
                    (root / "other.webm").symlink_to(root / "untitled.tmp")
                except OSError:
                    pass
        finally:
            await fabric.shutdown()
    asyncio.run(seed())
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == chat
        request(ws, "files", "recordings:get", chat_id=chat)
        listed = frame(ws, "browser:recordings", request_id="files")
        assert [(f["name"], f["bytes"], f["complete"]) for f in listed["items"]] == [("owner.webm", 3, True)]
        request(ws, "other", "recordings:get", chat_id="someone-else")
        assert "items" not in frame(ws, "browser:recordings", request_id="other")


@pytest.mark.parametrize("decision", ["retry", "cancel", "unavailable"])
def test_external_selection_never_dispatches_until_owner_confirms(tmp_path, provider, decision):
    provider.tool = {"category": "explore", "code": """
try:
    browser.tabs()
    print("observed-owned")
except Exception:
    print("held-back")
"""}
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        store = BrowserFabricStore(data_dir=str(tmp_path / "data"))
        store.update_browser_preference(chat, selection={"mode": "managed"})
        request(ws, "owner", "host:register", selection_recovery=decision != "unavailable")
        frame(ws, "browser:host:registered", available=True)
        submit(ws, chat, "open", "inspect the local fixture")
        start = frame(ws, "start", ticket_id="open")
        run = start["run_id"]
        observed = []
        if decision != "unavailable":
            prompt = frame(ws, "browser:state", chat_id=chat)
            assert prompt["state"] == "selection_required"
            assert prompt["run_id"] == run and prompt["admission_id"] == start["admission_id"]
            op = prompt["pending_operation_id"]
            assert op and "cancel" in prompt["actions"]

            def resolve(sock, name, operation, action):
                request(sock, name, "resolve", chat_id=chat, operation_id=operation, action=action)
                return frame(sock, "browser:resolve:result", request_id=name)["ok"]

            with host.ws() as other:
                assert native_session(other) == chat
                assert not resolve(other, "foreign", op, "cancel")
            assert not resolve(ws, "old", "obsolete", "retry")
            assert not resolve(ws, "unselected", op, "retry")
            if decision == "retry":
                updated = select(ws, "choose", prompt["revision"], {"mode": "embedded"}, chat)
                assert updated["ok"]
                request(ws, "waiting", "state:get", chat_id=chat)
                pending = frame(ws, "browser:state", request_id="waiting")
                assert pending["pending_operation_id"] == op and "retry" in pending["actions"]
            assert resolve(ws, "answer", op, decision)
        while True:
            msg = json.loads(ws.recv(timeout=12))
            if msg["type"] == "browser:host:command":
                command = msg["command"]
                assert command["owner_chat_id"] == chat and command["run_id"] == run
                observed.append(command["action"])
                browser_reply(ws, msg, tabs=[])
            if msg["type"] == "run:settled":
                assert msg["run_id"] == run
                break
        assert [x for x in observed if x != "cleanup_run"] == (["tabs"] if decision == "retry" else [])
        assert len(provider.calls) == 2
        report = provider.calls[-1]["messages"][-1]
        assert report["role"] == "tool"
        assert ("observed-owned" if decision == "retry" else "held-back") in json.loads(report["content"])["text"]
        if decision != "unavailable":
            assert not resolve(ws, "repeated", op, "retry")

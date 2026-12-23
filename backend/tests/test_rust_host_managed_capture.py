"""A user-controlled image never becomes tool output or a model request."""

import base64
import hashlib
import json
import re
import struct

import psutil

from tests.test_rust_host import frame, provider, running
from tests.test_rust_host_browser_settings import register, request
from tests.test_rust_host_managed_browser import choose, pytestmark, site, tool
from tests.test_rust_host_windows import moved, pinned, read


def setup(ws):
    hello = frame(ws, "hello", view_role="main")
    assert hello["managed_tab_capture"] is True
    sid = hello["view_chat_id"]
    read(ws, sid, True)
    register(ws)
    assert choose(ws, sid, 0)["revision"] == 1
    return sid


def call(ws, sid, key, action, ok=True, **params):
    request(ws, key, "managed:" + action, chat_id=sid, **params)
    kind = "browser:managed:" + {"tabs:get": "tabs", "capture": "captured", "confirm": "confirmed"}[action]
    reply = frame(ws, kind, request_id=key, chat_id=sid)
    assert reply["ok"] is ok, tuple(reply)
    if not ok:
        assert reply == {"type": kind, "ok": False, "chat_id": sid, "request_id": key,
                         "error": "managed_capture_unavailable"}
    return reply


def open_page(ws, provider, sid, url):
    assert "opened" in tool(ws, provider, sid, "new", f"""
page = browser.new_page(url={url!r})
assert 'Fixture' in [e.metadata['name'] for e in page.observe().elements]
print('opened')
""")


def selected(ws, sid, key, url):
    data = call(ws, sid, key, "tabs:get")
    assert data["revision"] == 1 and data["expires_in_ms"] == 30_000
    tab, = data["tabs"]
    assert set(tab) == {"tab_id", "owner_chat_id", "origin", "proof", "document_epoch"}
    assert tab.pop("owner_chat_id") == sid
    assert tab["origin"] == url.rsplit("/", 1)[0]
    assert re.fullmatch("url:[a-f0-9]{48}", tab["tab_id"])
    assert re.fullmatch("[a-f0-9]{48}", tab["proof"])
    assert 1 <= tab["document_epoch"] <= 2**52
    return {"revision": 1, **tab}


def preview(ws, sid, key, url):
    target = selected(ws, sid, key, url)
    reply = call(ws, sid, key + ".capture", "capture", **target)
    assert reply["expires_in_ms"] == 30_000
    assert re.fullmatch("[a-f0-9]{48}", reply["proof"]) and target["proof"] != reply["proof"]
    assert all(reply[k] == v for k, v in target.items() if k != "proof")
    raw = base64.b64decode(reply.pop("data_b64"), validate=True)
    assert reply["media_type"] == "image/png" and raw.startswith(b"\x89PNG\r\n\x1a\n")
    assert reply["image_sha256"] == hashlib.sha256(raw).hexdigest()
    assert struct.unpack(">II", raw[16:24]) == (reply["image_width"], reply["image_height"])
    return {**target, "proof": reply["proof"], "image_sha256": reply["image_sha256"]}


def test_inventory_is_passive_and_only_one_preview_can_be_accepted(tmp_path, provider, site):
    url, visits = site
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = setup(ws)
        assert not call(ws, sid, "empty", "tabs:get")["tabs"]
        assert not psutil.Process(host.proc.pid).children()
        assert not visits and not provider.calls
        open_page(ws, provider, sid, url)
        count = len(provider.calls)
        assert len(visits) == 1
        ready = preview(ws, sid, "first", url)
        reply = call(ws, sid, "accept", "confirm", **ready)
        assert "proof" not in reply and "data_b64" not in reply
        assert all(reply[k] == v for k, v in ready.items() if k != "proof")
        call(ws, sid, "reuse", "confirm", False, **ready)
        ready = preview(ws, sid, "second", url)
        call(ws, sid, "edited", "confirm", False, **{**ready, "image_sha256": "0" * 64})
        call(ws, sid, "old", "confirm", False, **ready)
        for i, (field, changed) in enumerate([
            ("origin", url), ("revision", 2), ("tab_id", "url:" + "a" * 48),
            ("proof", "0" * 48), ("document_epoch", 0), ("url", url),
        ]):
            target = selected(ws, sid, f"target{i}", url)
            call(ws, sid, f"bad{i}", "capture", False, **{**target, field: changed})
            call(ws, sid, f"used{i}", "capture", False, **target)
        assert len(provider.calls) == count and len(visits) == 1
        host.shutdown()


def test_revalidate_when_document_or_owner_changes_before_add(tmp_path, provider, site):
    url, visits = site
    with running(tmp_path, mode="native") as host, host.ws() as main:
        sid = setup(main)
        open_page(main, provider, sid, url)
        ready = preview(main, sid, "pre", url)
        assert "navigated" in tool(main, provider, sid, "same-url",
                                    f"page.navigate(url={url!r}); print('navigated')")
        assert len(visits) == 2
        call(main, sid, "same", "confirm", False, **ready)
        count = len(provider.calls)
        newer = preview(main, sid, "pre2", url)
        assert newer["document_epoch"] != ready["document_epoch"]
        with host.ws(pinned(sid, view_handoff=1)) as window:
            hello = frame(window, "hello", view_handoff=True)
            assert not hello.get("managed_tab_capture")
            read(window, sid, False)
            key = hello["submission_origin"]
            moved(main, window, sid, key)
            call(main, sid, "outside", "tabs:get", False)
            call(window, sid, "wrong", "tabs:get", False)
            call(window, sid, "detached", "confirm", False, **newer)
            moved(main, window, sid, key, "return", "back")
        call(main, sid, "retired", "confirm", False, **newer)
        pending = selected(main, sid, "near", url)
        main.send(json.dumps({"type": "chat:session:new", "request_id": "other"}))
        other = frame(main, "chat:session")["session"]["id"]
        assert other != sid
        call(main, sid, "elsewhere", "capture", False, **pending)
        read(main, sid, True)
        call(main, sid, "returned", "capture", False, **pending)
        ready = preview(main, sid, "replace", url)
        with host.ws() as other_main:
            frame(other_main, "hello")
            read(other_main, sid, True)
            call(other_main, sid, "viewer", "confirm", False, **ready)
            register(other_main)
            call(main, sid, "lost", "confirm", False, **ready)
            call(other_main, sid, "substitute", "confirm", False, **ready)
            target = selected(other_main, sid, "fresh", url)
            assert choose(other_main, sid, 1, "replaced", {"mode": "embedded"})["ok"]
            call(other_main, sid, "released", "capture", False, **target)
        assert len(provider.calls) == count and len(visits) == 2
        host.shutdown()

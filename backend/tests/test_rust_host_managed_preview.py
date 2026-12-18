"""Headless tab previews stay bound to the main chat and its exact approval."""

import base64
import hashlib

import psutil
import pytest

from tests.test_rust_host import frame, provider, running
from tests.test_rust_host_browser_revoke import revoke
from tests.test_rust_host_managed_browser import pytestmark, site
from tests.test_rust_host_managed_capture import call, open_page
from tests.test_rust_host_managed_only import choose, register
from tests.test_rust_host_windows import moved, pinned, read


SCHEMA = "variant1.managed-preview.v1"


def setup(ws):
    hello = frame(ws, "hello", view_role="main")
    sid = hello["view_chat_id"]
    read(ws, sid, True)
    register(ws)
    return sid, hello.get("managed_browser_preview")


def review(ws, sid, key, url):
    data = call(ws, sid, key, "tabs:get", schema=SCHEMA, revision=1)
    assert (data["schema"], data["revision"], data["expires_in_ms"]) == (SCHEMA, 1, 30_000)
    target, = data["tabs"]
    assert target.pop("owner_chat_id") == sid
    assert target["origin"] == url.rsplit("/", 1)[0]
    assert set(target) == {"tab_id", "document_epoch", "proof", "origin"}
    return dict(target, schema=SCHEMA, revision=1)


def preview(ws, sid, key, url):
    target = review(ws, sid, key, url)
    image = call(ws, sid, key + ".preview", "capture", **target)
    assert all(image[k] == v for k, v in target.items() if k != "proof")
    assert image["proof"] != target["proof"] and image["expires_in_ms"] == 30_000
    raw = base64.b64decode(image["data_b64"], validate=True)
    assert raw.startswith(b"\x89PNG\r\n\x1a\n")
    assert hashlib.sha256(raw).hexdigest() == image["image_sha256"]
    return dict(target, image_sha256=image["image_sha256"], proof=image["proof"])


@pytest.mark.parametrize("mode", ["native", "native-trial"])
def test_headless_inventory_only_on_current_live_grant(tmp_path, provider, mode):
    with running(tmp_path, mode=mode) as host, host.ws() as ws:
        sid, capability = setup(ws)
        call(ws, sid, "unapproved", "tabs:get", False, schema=SCHEMA, revision=1)
        assert choose(ws, sid, 0)["approved_for_process"]
        for invalid in (
            {}, {"revision": 1}, {"schema": SCHEMA}, {"revision": True, "schema": SCHEMA},
            {"revision": 1, "schema": "old"}, {"revision": 2, "schema": SCHEMA},
            {"revision": 1, "schema": SCHEMA, "extra": 0},
        ):
            call(ws, sid, "bad", "tabs:get", False, **invalid)
        empty = call(ws, sid, "empty", "tabs:get", schema=SCHEMA, revision=1)
        assert capability is True and not empty["tabs"] and empty["schema"] == SCHEMA
        assert not psutil.Process(host.proc.pid).children() and not provider.calls
        assert revoke(ws, sid)["ok"]
        call(ws, sid, "revoked", "tabs:get", False, schema=SCHEMA, revision=1)
        assert not provider.calls


def test_headless_preview_proof_cannot_be_replayed_or_moved(tmp_path, provider, site):
    url, visits = site
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid, _ = setup(ws)
        assert choose(ws, sid, 0)["approved_for_process"]
        open_page(ws, provider, sid, url)
        count = len(provider.calls)
        target = review(ws, sid, "list", url)
        call(ws, sid, "stale", "capture", False, **dict(target, revision=2))
        call(ws, sid, "invalidated", "capture", False, **target)
        target = review(ws, sid, "list2", url)
        call(ws, sid, "old", "capture", False, **dict(target, schema="old"))
        reviewed = preview(ws, sid, "inspect", url)
        call(ws, sid, "changed", "confirm", False, **dict(reviewed, image_sha256="0" * 64))
        call(ws, sid, "consumed", "confirm", False, **reviewed)
        ready = preview(ws, sid, "again", url)
        with host.ws() as other:
            frame(other, "hello")
            read(other, sid, True)
            call(other, sid, "other", "confirm", False, **ready)
        result = call(ws, sid, "confirm", "confirm", **ready)
        assert (result["schema"], result["revision"], result["image_sha256"]) == (SCHEMA, 1, ready["image_sha256"])
        assert "data_b64" not in result and "proof" not in result
        call(ws, sid, "replay", "confirm", False, **ready)
        stale = preview(ws, sid, "handoff", url)
        with host.ws(pinned(sid, view_handoff=1)) as other:
            hello = frame(other, "hello", view_handoff=True)
            assert hello["managed_browser_preview"] is False
            read(other, sid, False)
            moved(ws, other, sid, hello["submission_origin"])
            call(other, sid, "detached", "confirm", False, **stale)
            moved(ws, other, sid, hello["submission_origin"], "return", "back")
        call(ws, sid, "returned", "confirm", False, **stale)
        pending = preview(ws, sid, "last", url)
        assert revoke(ws, sid)["ok"]
        call(ws, sid, "withdrawn", "confirm", False, **pending)
        assert len(provider.calls) == count and len(visits) == 1

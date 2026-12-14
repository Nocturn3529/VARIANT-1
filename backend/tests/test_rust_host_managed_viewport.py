"""Exercise page sizing with a per-chat Chromium, isolated tabs and one-shot image reviews."""

import base64
import json
import struct

import pytest

from tests.test_rust_host import BINARY, finish, provider, running, submit
from tests.test_rust_host_browser_aliases import run_cell
from tests.test_rust_host_managed_browser import pytestmark as managed_only, site, tool
from tests.test_rust_host_managed_capture import call, open_page, preview, selected, setup


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def test_no_viewport_method_on_an_embedded_page(tmp_path, provider):
    output, commands, _ = run_cell(tmp_path, provider, """
view = browser.read(target_id="url:scope:1")
assert "set_viewport" not in view.page.describe()["method_signatures"]
assert not hasattr(view.page, "set_viewport")
print("verified")
""")
    assert output == "verified"
    assert [cmd["action"] for cmd in commands] == ["read"]


@managed_only
def test_managed_viewport_retires_prior_elements_and_image_reviews(tmp_path, provider, site):
    url, visits = site
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = setup(ws)
        open_page(ws, provider, sid, url)
        before = preview(ws, sid, "before", url)
        output = tool(ws, provider, sid, "fixed", """
old = page.observe()
sized = page.set_viewport(729, 413, idempotency_key="first-size")
rect = {"mode":"fixed","width":729,"height":413}
assert sized.value == {"viewport":rect}
assert sized.viewport == sized.result["viewport"] == sized.page.metadata["viewport"] == rect
assert sized.target["document_epoch"] == old.snapshot["document_epoch"]
try:
    old.elements[0].fill("stale")
except Exception:
    print("expired")
else:
    raise AssertionError("Previous observation allowed input")
fresh = page.observe()
assert fresh.snapshot["viewport"] == rect
fresh.elements[0].fill("東京 Δ")
page.observe().elements[1].click()
print(page.observe().text)
""")
        assert "expired" in output and "東京 Δ" in output, output
        call(ws, sid, "prior", "confirm", False, **before)
        current = call(ws, sid, "png", "capture", **selected(ws, sid, "new", url))
        assert (current["image_width"], current["image_height"]) == (729, 413)
        target = selected(ws, sid, "earlier", url)
        output = tool(ws, provider, sid, "automatic", """
auto = page.set_viewport(mode="auto")
assert auto.viewport == {"mode":"auto","width":1280,"height":800}
print(auto.viewport)
""")
        assert "auto" in output and "1280" in output, output
        call(ws, sid, "old-target", "capture", False, **target)
        current = call(ws, sid, "auto-png", "capture", **selected(ws, sid, "auto-tab", url))
        assert (current["image_width"], current["image_height"]) == (1280, 800)
        ready = preview(ws, sid, "rounded", url)
        output = tool(ws, provider, sid, "roundtrip", """
page.set_viewport(width=320, height=240, mode="explicit")
page.set_viewport(mode="auto")
print("restored")
""")
        assert "restored" in output, output
        call(ws, sid, "roundtrip-confirm", "confirm", False, **ready)
        assert visits == [""]
        host.shutdown()


@managed_only
def test_validation_and_idempotence_preserve_unaffected_reviews(tmp_path, provider, site):
    url, visits = site
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = setup(ws)
        open_page(ws, provider, sid, url)
        output = tool(ws, provider, sid, "resize", """
first = page.set_viewport(820, 600, idempotency_key='size-1')
print(first.operation_id)
""")
        assert "Error" not in output, output
        ready = preview(ws, sid, "current", url)
        output = tool(ws, provider, sid, "invalid", """
same = page.set_viewport(820, 600, idempotency_key='size-1')
assert same["replayed"] and same["operation_id"] == first.operation_id
for args in (
    {}, {"width":319,"height":240}, {"width":3841,"height":800},
    {"width":380,"height":239}, {"width":350,"height":2161},
    {"width":800,"height":True}, {"width":800.5,"height":400},
    {"mode":"auto","width":800}, {"mode":"fixed","height":240},
    {"width":800,"height":400,"mode":"fit"},
    {"width":800,"height":400,"idempotency_key":"size-1"},
):
    try:
        page.set_viewport(**args)
    except Exception:
        continue
    raise AssertionError(args)
assert page.observe().viewport == {"mode":"fixed","width":820,"height":600}
print("rejected")
""")
        assert "rejected" in output, output
        call(ws, sid, "same-preview", "confirm", **ready)
        other = preview(ws, sid, "sibling", url)
        output = tool(ws, provider, sid, "other", f"""
second = browser.new_page(url={url!r})
second.set_viewport(width=600, height=380)
assert page.observe().viewport["width"] == 820
assert second.observe().viewport["width"] == 600
print("two tabs")
""")
        assert "two tabs" in output, output
        call(ws, sid, "sibling-preview", "confirm", **other)
        output = tool(ws, provider, sid, "background", """
page.set_viewport(mode="auto")
assert browser.tabs()["current"].id == second.id
assert page.observe().viewport["height"] == 800
assert second.observe().viewport["height"] == 380
print("background")
""")
        assert "background" in output, output
        assert visits == ["", ""]
        host.shutdown()


@managed_only
def test_managed_size_with_explicit_screenshot_delivers_one_png(tmp_path, provider, site):
    url, visits = site
    code = f"""
page = browser.new_page(url={url!r})
initial = page.observe()
sized = page.set_viewport(777, 448, include_screenshot=True, idempotency_key="snapshot")
assert sized.screenshot.metadata["media_type"] == "image/png"
assert sized.screenshot.metadata["scope"] == initial.owner_chat_id
retry = page.set_viewport(777, 448, include_screenshot=True, idempotency_key="snapshot")
assert retry["replayed"] and retry["operation_id"] == sized.operation_id and "screenshot" not in retry
records = [r for r in initial.session.history("operations") if r["kind"] == "set_viewport"]
record, = records
assert record["state"] == "committed" and record["target_id"] == page.id
assert record["before"]["document_epoch"] == initial.snapshot["document_epoch"]
assert record["operation_id"] == sized.operation_id
print("verified")
"""
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = setup(ws)
        provider.tool = lambda prompt: {"category": "explore", "code": code} if prompt == "size" else None
        submit(ws, sid, "picture", "size")
        finish(ws, sid, "picture")
        messages = provider.calls[-1]["messages"]
        reply, = (json.loads(row["content"]) for row in messages if row["role"] == "tool")
        assert reply["status"] == "ok" and reply["text"].strip() == "verified", reply["text"]
        messages = json.dumps(messages)
        prefix = "data:image/png;base64,"
        assert messages.count(prefix) == 1
        png = base64.b64decode(messages.split(prefix)[1].split('"')[0], validate=True)
        assert png.startswith(b"\x89PNG\r\n\x1a\n")
        assert struct.unpack(">II", png[16:24]) == (777, 448)
        assert visits == [""]
        host.shutdown()

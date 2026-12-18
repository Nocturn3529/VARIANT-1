"""Review-bound attachment snapshots on the native desktop socket."""

import json

import pytest

from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit
from tests.test_rust_host_media import PNG, request, saved


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
MARKER = "inline-only-check-東京-1823"
TEXT = {"inline_only": True, "kind": "text", "name": "notes.md", "text": MARKER}
IMAGE = {"inline_only": True, "kind": "image", "name": "pixel.png", "mime": "image/png", "data": PNG}


def test_only_the_reviewed_turn_gets_large_text_and_image(tmp_path, provider):
    document = {**TEXT, "text": MARKER + " Ω" * 7900}
    snapshots = [document, IMAGE]
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
        assert frame(ws, "chat:session")["inline_attachments"] is True
        request(ws, sid, "message", attachments=snapshots)
        finish(ws, sid, "message")
        content = provider.calls[-1]["messages"][-1]["content"]
        assert document["text"] in content[0]["text"]
        assert content[1]["image_url"]["url"].startswith("data:image/png;base64,")
        request(ws, sid, "message", attachments=snapshots)
        previous = frame(ws, "chat:execution", ticket_id="message")["submission"]
        assert previous["status"] == "settled"
        request(ws, sid, "message", attachments=[TEXT])
        frame(ws, "chat:rejected", ticket_id="message", error="submission_ticket_conflict")
        assert len(provider.calls) == 1
        host.shutdown()
    root = tmp_path / "attachments" / "chat"
    assert not any(path.is_file() for path in root.rglob("*"))
    for path in tmp_path.rglob("*"):
        if path.is_file() and not path.is_symlink() and path.stat().st_size <= 32 << 20:
            data = path.read_bytes()
            assert MARKER.encode() not in data and PNG.encode() not in data, path.name
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        rows = saved(ws, sid)
        assert rows[0]["attachments"] == [{"kind": row["kind"], "name": row["name"]} for row in snapshots]
        assert "notes.md" in rows[0]["text"] and "pixel.png" in rows[0]["text"]
        submit(ws, sid, "later", "continue")
        finish(ws, sid, "later")
        for item in [rows, provider.calls[-1]]:
            surface = json.dumps(item, ensure_ascii=False)
            assert MARKER not in surface and "data:image" not in surface
        host.shutdown()


def test_invalid_batches_do_not_stage_partial_text_or_start_generation(tmp_path, provider):
    large = {**TEXT, "text": MARKER * 900}
    damaged = [
        [large, {**IMAGE, "data": "no!"}],
        [large, {**IMAGE, "mime": "image/jpeg"}],
        [large, {**IMAGE, "data": "data:image/png;base64," + PNG}],
        [large, {"name": "legacy", "text": "old", "kind": "text"}],
        [large, {**IMAGE, "name": "NOTES.MD"}],
        [{**TEXT, "name": "../elsewhere"}],
        [{**TEXT, "path": str(tmp_path / "unselected.txt")}],
        [{**TEXT, "text": "x" * 100000}],
        [{**TEXT, "text": "   "}],
        [{**TEXT, "text": "A\x00B"}],
        [{**TEXT, "inline_only": False}],
        [{**IMAGE, "name": f"{i}.png"} for i in range(5)],
    ]
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        for i, rows in enumerate(damaged):
            ticket = f"bad-{i}"
            request(ws, sid, ticket, attachments=rows)
            frame(ws, "chat:rejected", ticket_id=ticket, error="attachment_preparation_failed")
        assert not saved(ws, sid) and not provider.calls
        assert not any(p.is_file() for p in (tmp_path / "attachments" / "chat").rglob("*"))
        host.shutdown()


def test_inline_submission_requires_current_idle_main(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)

        def blocked(sock, name, **extra):
            request(sock, sid, name, attachments=[TEXT], **extra)
            frame(sock, "chat:rejected", ticket_id=name, error="inline_attachments_require_idle_view")

        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached, host.ws() as passive:
            frame(passive, "hello")
            blocked(passive, "unbound")
            assert native_session(detached) == sid
            blocked(detached, "detached")
        blocked(ws, "queued", delivery="queue")
        blocked(ws, "tabs", references=[{"tab_id": "unseen"}])
        request(ws, sid, "command", "/system-status", attachments=[TEXT])
        frame(ws, "chat:rejected", ticket_id="command", error="command_has_attachments")
        assert not provider.calls and not saved(ws, sid)
        submit(ws, sid, "running", "hold")
        try:
            assert provider.hold.wait(4)
            blocked(ws, "busy")
        finally:
            provider.release.set()
        frame(ws, "run:settled", session_id=sid)
        ws.send('{"type":"chat:session:new","request_id":"other"}')
        assert frame(ws, "chat:session")["session"]["id"] != sid
        blocked(ws, "old-view")
        assert len(provider.calls) == 1
        host.shutdown()

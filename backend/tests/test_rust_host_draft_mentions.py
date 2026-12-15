"""Peer references resolve to plain user text without a peer operation."""

import json

import pytest

from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running
from tests.test_rust_host_media import request, saved

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def view(ws, chat):
    ws.send(json.dumps({"type": "chat:session:get", "id": chat}))
    return frame(ws, "chat:session")


def setup(ws):
    target = native_session(ws)
    ws.send(json.dumps({"type": "chat:session:rename", "id": target, "title": "Design  東京"}))
    frame(ws, "chat:sessions")
    ws.send('{"type":"chat:session:new","request_id":"compose"}')
    reply = frame(ws, "chat:session")
    source = reply["session"]["id"]
    assert source != target
    return source, target, {"kind": "peer_mention", "owner_chat_id": source,
                            "peer_id": f"chat:{target}", "display_name": "Design 東京"}


def submitted_text(provider):
    content = provider.calls[-1]["messages"][-1]["content"]
    text, marker, context = content.partition("\n\n---\nHarness context for this turn (")
    assert marker and context.endswith("</variant1_current_context>")
    return text


def test_mention_sends_the_exact_label_once_without_waking_its_owner(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid, target, ref = setup(ws)
        assert view(ws, sid)["draft_mentions"] is True
        text = "Compare with the previous design."
        label = f"@Design 東京 (chat:{target})"
        request(ws, sid, "first", text, references=[ref])
        finish(ws, sid, "first")
        assert submitted_text(provider) == text + "\n\n" + label
        assert saved(ws, sid)[0]["text"] == text + "\n\n" + label
        request(ws, sid, "first", text, references=[ref])
        frame(ws, "chat:execution", ticket_id="first")
        request(ws, sid, "first", text, references=[dict(ref, display_name="other")])
        frame(ws, "chat:rejected", ticket_id="first", error="submission_ticket_conflict")
        request(ws, sid, "only", references=[ref])
        finish(ws, sid, "only")
        assert submitted_text(provider) == label
        attachment = {"kind": "text", "name": "note.txt", "inline_only": True, "text": "only this turn"}
        request(ws, sid, "file", references=[ref], attachments=[attachment])
        finish(ws, sid, "file")
        content = provider.calls[-1]["messages"][-1]["content"]
        assert label in content and attachment["text"] in content
        assert not saved(ws, target) and len(provider.calls) == 3
        host.shutdown()


def test_refuse_foreign_self_extra_or_changed_peers_without_falling_back_to_text(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid, target, ref = setup(ws)
        for i, rows in enumerate((
            [dict(ref, owner_chat_id=target)], [dict(ref, peer_id=f"chat:{sid}")],
            [dict(ref, peer_id="chat:missing")], [dict(ref, peer_id="other\u200b")],
            [dict(ref, display_name="Wrong")], [dict(ref, display_name="Design\n東京")],
            [dict(ref, display_name="")], [dict(ref, body="ignored")],
            [ref, ref], [ref, {"kind": "browser_tab"}], [ref] * 9,
        )):
            key = f"bad-{i}"
            request(ws, sid, key, "do not send", references=rows)
            frame(ws, "chat:rejected", ticket_id=key, error="draft_mention_changed")
        ws.send(json.dumps({"type": "chat:session:rename", "id": target, "title": "Renamed"}))
        frame(ws, "chat:sessions")
        request(ws, sid, "stale", "do not send", references=[ref])
        frame(ws, "chat:rejected", ticket_id="stale", error="draft_mention_changed")
        request(ws, sid, "mixed", references=[ref], attachments=[{"kind": "text", "text": "old"}])
        frame(ws, "chat:rejected", ticket_id="mixed", error="draft_mention_changed")
        assert saved(ws, sid) == [] and not provider.calls
        host.shutdown()


@pytest.mark.parametrize("mode", ["native", "native-trial"])
def test_requires_current_idle_regular_main(tmp_path, provider, mode):
    with running(tmp_path, mode=mode) as host, host.ws() as ws:
        sid, target, ref = setup(ws)
        assert view(ws, sid)["draft_mentions"] is (mode == "native")
        if mode == "native-trial":
            request(ws, sid, "trial", references=[ref])
            frame(ws, "chat:rejected", ticket_id="trial", error="draft_mention_changed")
        else:
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as dock:
                frame(dock, "hello")
                assert not view(dock, sid)["draft_mentions"]
                request(dock, sid, "pinned", references=[ref])
                frame(dock, "chat:rejected", ticket_id="pinned", error="draft_mention_changed")
            view(ws, target)
            request(ws, sid, "away", references=[ref])
            frame(ws, "chat:rejected", ticket_id="away", error="draft_mention_changed")
            view(ws, sid)
            request(ws, sid, "queued", delivery="follow_up", references=[ref])
            frame(ws, "chat:rejected", ticket_id="queued", error="inline_attachments_require_idle_view")
        assert not provider.calls
        host.shutdown()

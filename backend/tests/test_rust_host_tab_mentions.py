"""A reference to an embedded tab requires the exact document on the composing desktop."""

import json

import pytest

from tests.test_rust_host import BINARY, browser_reply, finish, frame, native_session, provider, register_browser, running
from tests.test_rust_host_media import request, saved, tab

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def register(ws):
    ws.send('{"type":"browser:host:register","request_id":"register"}')
    frame(ws, "browser:host:registered", request_id="register", available=True)


def reference(sid, **changes):
    return {"kind": "embedded_tab", **{k: v for k, v in tab(sid).items() if k not in ("active", "shown")},
            **changes}


def live(sid, **changes):
    return {**tab(sid), "loading": False, "document_ready": True, **changes}


def answer(ws, sid, rows):
    call = frame(ws, "browser:host:command")
    assert call["command"]["action"] == "tabs" and call["command"]["owner_chat_id"] == sid
    browser_reply(ws, call, tabs=rows)


def test_reviewed_tab_and_peer_share_one_turn_with_the_exact_snapshot(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        other = native_session(ws)
        ws.send(json.dumps({"type": "chat:session:rename", "id": other, "title": "Design"}))
        frame(ws, "chat:sessions")
        ws.send('{"type":"chat:session:new","request_id":"here"}')
        sid = frame(ws, "chat:session")["session"]["id"]
        register(ws)
        peer = {"kind": "peer_mention", "peer_id": f"chat:{other}", "owner_chat_id": sid,
                "display_name": "Design"}
        file = {"kind": "text", "inline_only": True, "name": "draft.txt", "text": "one turn only"}
        ref = reference(sid)
        request(ws, sid, "same", "read", references=[ref, peer], attachments=[file])
        answer(ws, sid, [live(sid)])
        finish(ws, sid, "same")
        content = provider.calls[-1]["messages"][-1]["content"]
        assert ref["url"] in content and ref["title"] in content
        assert f"@Design (chat:{other})" in content and file["text"] in content
        assert "is unavailable" not in content
        user = saved(ws, sid)[0]
        assert file["text"] not in json.dumps(user) and user["references"][0]["url"] == ref["url"]
        request(ws, sid, "same", "read", references=[ref, peer], attachments=[file])
        frame(ws, "chat:execution", ticket_id="same")
        request(ws, sid, "same", "read", references=[reference(sid, document_epoch=13), peer], attachments=[file])
        frame(ws, "chat:rejected", ticket_id="same", error="submission_ticket_conflict")
        assert len(provider.calls) == 1
        host.shutdown()


def test_stale_tab_never_commits_or_contacts_a_model(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        register(ws)
        current = live(sid)
        for index, rows in enumerate((
            [], [current, current], [live(sid, url="https://fixture.invalid/next")],
            [live(sid, title="new")], [live(sid, owner_chat_id="elsewhere")],
            [live(sid, document_epoch=13)], [live(sid, document_epoch=None)],
            [live(sid, loading=True)], [live(sid, document_ready=False)],
        )):
            ticket = f"changed-{index}"
            request(ws, sid, ticket, "private draft", references=[reference(sid)])
            answer(ws, sid, rows)
            frame(ws, "chat:rejected", ticket_id=ticket, error="draft_mention_changed")
        assert not saved(ws, sid) and not provider.calls
        host.shutdown()


def test_unusable_addresses_and_ambiguous_documents_stay_out_of_chat(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        register(ws)
        for index, value in enumerate((
            {"url": "about:blank"}, {"url": "https://account:example@fixture.invalid/"},
            {"url": "https://fixture.invalid/?access_token=example"},
            {"url": "https://fixture.invalid/#sample"}, {"url": "https://fixture.invalid/" + "x" * 2001},
            {"document_epoch": 0}, {"document_epoch": True}, {"title": "hidden\u200btext"},
        )):
            ticket = f"invalid-{index}"
            request(ws, sid, ticket, references=[reference(sid, **value)])
            answer(ws, sid, [live(sid, **value)])
            frame(ws, "chat:rejected", ticket_id=ticket, error="draft_mention_changed")
        assert not saved(ws, sid) and not provider.calls
        host.shutdown()


def test_no_substitute_browser_window_or_plain_text_retry(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as second:
        sid = native_session(ws)
        register_browser(second)
        request(ws, sid, "other", "text", references=[reference(sid)])
        frame(ws, "chat:rejected", ticket_id="other", error="draft_mention_changed")
        second.send('{"type":"chat:sessions"}')
        assert json.loads(second.recv(timeout=5))["type"] == "chat:sessions"
        assert not saved(ws, sid) and not provider.calls
        host.shutdown()

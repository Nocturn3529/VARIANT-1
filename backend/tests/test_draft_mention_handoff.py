"""An unsupported native reference cannot silently become an ordinary message."""

import asyncio
from unittest.mock import AsyncMock

import pytest

import ws_dispatch
from tests.test_ws_dispatch_chat import _chat_stack


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ["peer_mention", "embedded_tab", "mixed"])
async def test_native_draft_rejected_before_turn_or_queue(tmp_path, kind):
    calls = []

    async def run(_socket, text, session, **kw):
        calls.append(text)
        session.busy = False

    server, registry, repository, owner, chat = _chat_stack(tmp_path, run)
    before = registry.queue_snapshot(chat)
    peer = {"kind": "peer_mention", "peer_id": "chat:another", "owner_chat_id": chat, "display_name": "Peer"}
    tab = {"kind": "embedded_tab", "tab_id": "url:example", "owner_chat_id": chat, "title": "Example",
           "url": "https://fixture.invalid/", "document_epoch": 4}
    refs = {"peer_mention": [peer], "embedded_tab": [tab], "mixed": [None, peer, tab]}[kind]
    ws = AsyncMock()
    await ws_dispatch.HANDLERS["chat"](server, ws, owner, {
        "type": "chat", "session_id": chat, "client_id": "client", "ticket_id": "first",
        "request_id": "req", "text": "do not send this part by itself", "references": refs,
    })
    await asyncio.sleep(0)
    if owner.active.turn_task is not None:
        await owner.active.turn_task
    assert not calls
    assert not registry.active_admission(chat) and registry.queue_snapshot(chat) == before
    assert repository.get_ticket("first") is None
    ws.send_json.assert_awaited_once()
    reply = ws.send_json.await_args.args[0]
    assert reply["type"] == "chat:rejected" and reply["error"] == "native_draft_required"
    assert (reply["session_id"], reply["request_id"], reply["ticket_id"]) == (chat, "req", "first")


@pytest.mark.asyncio
async def test_unmarked_chat_and_literal_peer_text_keep_working(tmp_path):
    calls = []

    async def run(_socket, text, session, **kw):
        calls.append(text)
        session.busy = False

    server, _, _, owner, chat = _chat_stack(tmp_path, run)
    text = "A question\n\n@Peer (chat:another)"
    await ws_dispatch.HANDLERS["chat"](server, AsyncMock(), owner, {
        "type": "chat", "session_id": chat, "ticket_id": "other", "request_id": "send", "text": text,
    })
    await owner.active.turn_task
    assert calls == [text]

"""Only a fresh, durable peer message changes the currently subscribed owners."""

import json
import time

import pytest

from tests.host.test_host import BINARY, finish, frame, native_session, provider, running, submit, worker_reply


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


def select(ws, chat):
    ws.send(json.dumps({"type": "chat:session:get", "id": chat}))
    assert frame(ws, "chat:session")["session"]["id"] == chat


def new_chat(ws, key):
    ws.send(json.dumps({"type": "chat:session:new", "request_id": key}))
    return frame(ws, "chat:session")["navigation"]["effective_id"]


def request(ws, kind, chat, request_id, **args):
    ws.send(json.dumps({"type": "peers:" + kind, "chat_id": chat, "request_id": request_id, **args}))
    notices = []
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        data = json.loads(ws.recv(timeout=max(.1, deadline - time.monotonic())))
        if data["type"] == "peer:changed":
            notices.append(data)
        elif data["type"] == "peers:result" and data["request_id"] == request_id:
            return data, notices
    pytest.fail("Missing peer result")


def notice(chat, row):
    return {"type": "peer:changed", "chat_id": chat, "peer_id": "chat:" + chat,
            "message_id": row["message_id"], "revision": row["revision"]}


def check(ws, chat, rows):
    reply, events = request(ws, "inbox", chat, "read")
    assert reply["ok"], reply
    assert events == [notice(chat, row) for row in rows]
    return reply["result"]["messages"]


def test_exact_peers_receive_one_invalidation_after_commit_without_body_or_replay(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as sender:
        first = native_session(sender)
        second = new_chat(sender, "recipient")
        other = new_chat(sender, "observer")
        select(sender, first)
        with (host.ws() as recipient, host.ws() as observer,
              host.ws(f"&view_role=detached_chat&view_chat_id={second}") as pinned):
            frame(recipient, "hello")
            frame(observer, "hello")
            frame(pinned, "hello")
            select(recipient, second)
            select(observer, other)
            body = {"peer_id": "chat:" + second, "message_kind": "notice", "text": "private note Δ"}
            sent, events = request(sender, "send", first, "paper", **body)
            assert sent["ok"], sent
            row = sent["result"]
            assert events == [notice(first, row)]
            for sock in (recipient, pinned):
                assert check(sock, second, [row])[0]["message_id"] == row["message_id"]
            assert check(observer, other, []) == []
            again, events = request(sender, "send", first, "paper", **body)
            assert again["ok"] and again["result"]["message_id"] == row["message_id"] and not events
            conflict, events = request(sender, "send", first, "paper", **dict(body, text="changed"))
            assert not conflict["ok"] and not events
            with host.ws() as later:
                frame(later, "hello")
                select(later, second)
                assert len(check(later, second, [])) == 1
            select(recipient, other)
            result, events = request(pinned, "reply", second, "answer", message_id=row["message_id"], text="done")
            assert result["ok"], result
            assert events == [notice(second, result["result"])]
            check(sender, first, [result["result"]])
            check(observer, other, [])
            check(recipient, other, [])
    assert not provider.calls


def test_agent_peer_updates_only_after_fresh_insert(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as sender:
        first = native_session(sender)
        second = new_chat(sender, "target")
        select(sender, first)
        with host.ws() as recipient, host.ws() as source:
            frame(recipient, "hello")
            select(recipient, second)
            frame(source, "hello")
            select(source, first)
            provider.tool = {"category": "operate", "code": f"""
one = peers.send(target_peer_id="chat:{second}", text="fixture", message_kind="notice", request_id="only")
two = peers.send(target_peer_id="chat:{second}", text="fixture", message_kind="notice", request_id="only")
assert one.id == two.id
print(one.id)
"""}
            submit(sender, first, "delivery", "send the local fixture")
            finish(sender, first, "delivery")
            reply = worker_reply(provider)
            assert reply["status"] == "ok", reply
            data, events = request(recipient, "inbox", second, "read")
            [row] = data["result"]["messages"]
            assert row["message_id"] == reply["text"].strip()
            assert events == [notice(second, row)]
            check(source, first, [row])
            check(recipient, second, [])
    assert len(provider.calls) == 2

"""Admission ownership across native windows on one authenticated host."""

import json
from urllib.parse import urlencode

import pytest
from websockets.exceptions import InvalidHandshake

from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit
from tests.test_rust_host_media import request


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
STATE = "chat:window:state"


def pinned(chat, **extra):
    return "&" + urlencode({"view_role": "detached_chat", "view_chat_id": chat, **extra})


def read(sock, chat, allowed):
    sock.send(json.dumps({"type": "chat:session:get", "id": chat}))
    data = frame(sock, "chat:session")
    assert data["session"]["id"] == chat
    assert data["inline_attachments"] is allowed
    return data["session"]


def open_window(sock, chat):
    msg = frame(sock, "hello", view_handoff=True, view_role="detached_chat", view_chat_id=chat)
    assert msg["chat_windows"] is True
    read(sock, chat, False)
    return msg["submission_origin"]


def control(sock, chat, action, token, window=None, **extra):
    data = {"type": "chat:window:" + action, "session_id": chat, "request_id": token, **extra}
    if window is not None:
        data["window_id"] = window
    sock.send(json.dumps(data))
    return frame(sock, STATE, session_id=chat, request_id=token)


def moved(src, dst, chat, window, action="detach", token="transfer"):
    result = control(src, chat, action, token, window)
    assert result == {"type": STATE, "session_id": chat, "request_id": token, "window_id": window,
                      "state": "detached" if action == "detach" else "docked", "ok": True}
    assert frame(dst, STATE, request_id=token) == result


def denied(sock, chat, ticket):
    submit(sock, chat, ticket, "must never reach provider")
    frame(sock, "chat:rejected", ticket_id=ticket, session_id=chat, error="window_not_owner")


def test_window_transfer_requires_ready_exact_view_and_one_use_socket(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as main:
        hello = frame(main, "hello", view_role="main", view_handoff=False)
        assert hello["chat_windows"] is True
        chat = hello["view_chat_id"]
        for query in ("&view_handoff=1", pinned(" " + chat, view_handoff=1),
                      pinned(chat, view_handoff="true"), pinned(chat, view_handoff=0),
                      pinned("missing", view_handoff=1), pinned(chat, view_handoff=1) + "&view_handoff=1"):
            with pytest.raises(InvalidHandshake):
                host.ws(query)
        with host.ws(pinned(chat, view_handoff=1)) as window, host.ws(pinned(chat)) as existing:
            key = frame(window, "hello")["submission_origin"]
            old = frame(existing, "hello", view_handoff=False)["submission_origin"]
            denied(window, chat, "early")
            read(main, chat, True)
            assert control(main, chat, "detach", "before-read", key)["error"] == "stale_window"
            read(window, chat, False)
            assert control(window, chat, "get", "pending")["state"] == "waiting"
            assert control(main, chat, "detach", "old", old)["ok"] is False
            assert control(main, chat, "detach", "wrong-spelling", key + " ")["ok"] is False
            assert control(main, chat, "detach", "extra", key, auto=True)["ok"] is False
            assert control(window, chat, "detach", "self", key)["ok"] is False
            moved(main, window, chat, key)
            denied(main, chat, "main")
            denied(existing, chat, "legacy")
            read(main, chat, False)
            read(window, chat, True)
            request(window, chat, "private", attachments=[
                {"inline_only": True, "name": "notes.md", "kind": "text", "text": "one scoped file"}])
            finish(window, chat, "private")
            assert "one scoped file" in json.dumps(provider.calls[0])
            moved(window, main, chat, key, "return", "back")
            assert control(main, chat, "detach", "expired", key)["ok"] is False
            denied(window, chat, "retired")
            read(main, chat, True)
            submit(main, chat, "after", "redocked")
            finish(main, chat, "after")
            assert len(provider.calls) == 2
        host.shutdown()


def test_peer_delivery_requires_a_current_main_view_through_window_transfer(tmp_path):
    def operator(sock, operation, chat, request):
        sock.send(json.dumps({"type": "peers:grok:" + operation, "chat_id": chat, "request_id": request}))
        return frame(sock, "peers:result", chat_id=chat, request_id=request, operation="grok:" + operation)

    with running(tmp_path, mode="native") as host, host.ws() as main:
        chat = frame(main, "hello")["view_chat_id"]
        assert operator(main, "status", chat, "passive")["error"]["code"] == "peer_view_required"
        read(main, chat, True)
        assert operator(main, "status", chat, "active")["result"]["published"] is False
        with host.ws(pinned(chat, view_handoff=1)) as window:
            key = open_window(window, chat)
            moved(main, window, chat, key)
            for sock in [main, window]:
                for op in ["status", "delivery"]:
                    denied = operator(sock, op, chat, "detached-" + op)
                    assert denied["error"]["code"] == "peer_view_required"
                    assert denied["error"]["commit_state"] == "not_committed"
            moved(window, main, chat, key, "return", "back")
            assert operator(main, "status", chat, "back")["result"]["published"] is False
        host.shutdown()


def test_competing_detach_requests_cannot_both_claim_one_chat(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as a, host.ws() as b:
        chat = native_session(a)
        assert native_session(b) == chat
        with host.ws(pinned(chat, view_handoff=1)) as one, host.ws(pinned(chat, view_handoff=1)) as two:
            peers = [(a, one, open_window(one, chat)), (b, two, open_window(two, chat))]
            for parent, _, key in peers:
                parent.send(json.dumps({"type": "chat:window:detach", "session_id": chat,
                                        "request_id": "race", "window_id": key}))
            results = [frame(p, STATE, request_id="race") for p, _, _ in peers]
            assert sorted(r["ok"] for r in results) == [False, True]
            winner = next(i for i, row in enumerate(results) if row["ok"])
            parent, child, key = peers[winner]
            assert frame(child, STATE, state="detached") == results[winner]
            denied(peers[1 - winner][1], chat, "loser")
            assert control(parent, chat, "detach", "race", key)["ok"] is False
            assert control(child, chat, "get", "read")["state"] == "detached"
            parent.send(json.dumps({"type": "chat:session:delete", "request_id": "delete", "id": chat}))
            frame(parent, "chat:session:error", session_id=chat, error="window_not_owner")
            moved(child, parent, chat, key, "return")
            assert provider.calls == []
        host.shutdown()


def test_distinct_main_cannot_take_a_window_or_observe_its_token(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as main, host.ws() as other:
        chat = native_session(main)
        assert chat == native_session(other)
        with host.ws(pinned(chat, view_handoff=1)) as child, host.ws(pinned(chat, view_handoff=1)) as rival:
            key = open_window(child, chat)
            second = open_window(rival, chat)
            moved(main, child, chat, key)
            for stranger in (other, rival):
                status = control(stranger, chat, "get", "observe")
                assert status["state"] == "elsewhere" and status["window_id"] == ""
                assert control(stranger, chat, "return", "foreign", key)["ok"] is False
                denied(stranger, chat, "forbidden")
            assert control(other, chat, "detach", "take", second)["ok"] is False
            main.send('{"type":"chat:session:new","request_id":"new"}')
            fresh = frame(main, "chat:session")["navigation"]["effective_id"]
            assert fresh != chat
            assert control(child, fresh, "get", "other-chat")["ok"] is False
            child.send(json.dumps({"type": "chat:session:get", "id": fresh}))
            frame(child, "error", error="detached_chat_owner_mismatch")
            submit(main, fresh, "another", "this stays in the main window")
            finish(main, fresh, "another")
            assert control(main, chat, "get", "reconcile")["window_id"] == key
            moved(main, child, chat, key, "return")
            assert control(main, chat, "get", "lost-return")["state"] == "docked"
            assert control(main, chat, "detach", "wrong-view", second)["ok"] is False
            assert len(provider.calls) == 1
        host.shutdown()


@pytest.mark.parametrize("detach_first", [False, True])
def test_transfer_requires_an_idle_chat(tmp_path, provider, detach_first):
    with running(tmp_path, mode="native") as host, host.ws() as main:
        chat = native_session(main)
        with host.ws(pinned(chat, view_handoff=1)) as child:
            key = open_window(child, chat)
            if detach_first:
                moved(main, child, chat, key)
            owner, blocked = (child, main) if detach_first else (main, child)
            submit(owner, chat, "held", "hold")
            turn = frame(owner, "start", ticket_id="held")
            try:
                assert provider.hold.wait(4)
                op = "return" if detach_first else "detach"
                assert control(main, chat, op, "busy", key)["error"] == "window_busy"
                denied(blocked, chat, "busy-peer")
                if detach_first:
                    main.send(json.dumps({"type": "cancel", "session_id": chat,
                                          "run_id": turn["run_id"], "admission_id": turn["admission_id"]}))
                    frame(main, "cancelling", accepted=False, error="window_not_owner")
                    main.send(json.dumps({"type": "chat:queue:continue", "session_id": chat}))
                    frame(main, "error", error="window_not_owner")
            finally:
                provider.release.set()
            frame(owner, "done", run_id=turn["run_id"], durable=True, status="ok")
            frame(owner, "run:settled", run_id=turn["run_id"])
            moved(main, child, chat, key, op, "idle")
            assert len(provider.calls) == 1
        host.shutdown()


@pytest.mark.parametrize("close_main", [False, True])
def test_disconnection_retires_transfer_without_replaying_input(tmp_path, provider, close_main):
    with running(tmp_path, mode="native") as host, host.ws() as main:
        chat = native_session(main)
        with host.ws(pinned(chat, view_handoff=1)) as child:
            key = open_window(child, chat)
            moved(main, child, chat, key)
            leaving, surviving = (main, child) if close_main else (child, main)
            leaving.close()
            frame(surviving, STATE, reason="disconnected", request_id="", state="docked", window_id=key)
            assert control(surviving, chat, "get", "retry-read")["state"] == "docked"
            if close_main:
                denied(child, chat, "disowned")
            else:
                read(main, chat, True)
            with host.ws() as next_main:
                assert native_session(next_main) == chat
                assert control(next_main, chat, "detach", "reuse", key)["ok"] is False
                submit(next_main, chat, "fresh", "independent turn")
                finish(next_main, chat, "fresh")
            assert len(provider.calls) == 1
        host.shutdown()

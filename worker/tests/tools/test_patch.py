"""One-time native patch reviews over the actual broker and CPython kernel."""

import hashlib
import json
from pathlib import Path

import pytest

from tests.host.test_host import BINARY, finish, frame, native_session, provider, running, submit, worker_reply

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def register(ws, allowed=True):
    ws.send('{"type":"patch:review:register","request_id":"register"}')
    assert frame(ws, "patch:review:registered", request_id="register")["ok"] is allowed


def edit(root, provider):
    target = root / "target.txt"
    target.write_text("before\nprivate line\n")
    provider.tool = {"category": "build", "code": """
result = tools.apply_patch(changes=[
    dict(path='target.txt',action='replace',find='before',replace='after',expected_matches=1),
    dict(path='marker.txt',action='create',content='Δ\\n'),
])
print('approved fixture')
"""}
    return target


def review(ws, chat):
    submit(ws, chat, "ticket", "request a change")
    start = frame(ws, "start", session_id=chat)
    event = frame(ws, "patch:review:request", chat_id=chat, run_id=start["run_id"])
    assert event["admission_id"] == start["admission_id"] and 0 < event["remaining_ms"] <= 120000
    preview = event["preview"]
    assert preview["complete"] and preview["schema"] == "variant1.patch-review.v1"
    assert preview["chat_id"] == chat and preview["run_id"] == event["run_id"]
    assert preview["kernel_generation"] > 0 and preview["workspace_revision"] >= 0
    assert len(preview["files"]) == 2
    canonical = json.dumps({k: v for k, v in preview.items() if k != "preview_digest"},
                           sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()
    assert hashlib.sha256(canonical).hexdigest() == preview["preview_digest"]
    response = {k: event[k] for k in ("chat_id", "request_id", "run_id", "admission_id")}
    response.update(type="patch:review:response", approved=True, approval_id=preview["approval_id"],
                    preview_digest=preview["preview_digest"])
    return preview, response


def answer(ws, response, accepted):
    ws.send(json.dumps(response))
    reply = frame(ws, "patch:review:ack", request_id=response["request_id"])
    assert reply["accepted"] is accepted
    assert reply["approved"] is (accepted and response["approved"])


def test_one_time_review_is_bound_to_the_main_connection_and_exact_preview(tmp_path, provider):
    target = edit(tmp_path, provider)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        register(ws)
        preview, response = review(ws, chat)
        files = {Path(r["path"].removeprefix("\\\\?\\")): r for r in preview["files"]}
        assert set(files) == {target.resolve(), tmp_path.resolve() / "marker.txt"}
        before = target.read_bytes()
        assert files[target.resolve()]["base"]["sha256"] == hashlib.sha256(before).hexdigest()
        assert "+after" in files[target.resolve()]["diff"]
        with host.ws() as other, host.ws(f"&view_role=detached_chat&view_chat_id={chat}") as detached:
            assert native_session(other) == chat
            register(other)
            frame(detached, "hello")
            register(detached, False)
            answer(other, response, False)
            answer(detached, response, False)
        assert target.read_text().startswith("before") and not (tmp_path / "marker.txt").exists()
        answer(ws, response, True)
        frame(ws, "run:settled", run_id=response["run_id"])
        assert target.read_bytes() == before.replace(b"before", b"after", 1), worker_reply(provider)
        assert (tmp_path / "marker.txt").read_bytes() == "Δ\n".encode("utf-8")
        assert "approved fixture" in worker_reply(provider)["text"]
        answer(ws, response, False)
        assert len(provider.calls) == 2
        assert "private line" not in json.dumps(provider.calls)
        assert "patch-review.v1" not in json.dumps(provider.calls)
        host.shutdown()


@pytest.mark.parametrize("reason", ["decline", "digest", "admission", "change", "switch", "stop"])
def test_no_write_on_refusal_expired_authority_or_changed_base(tmp_path, provider, reason):
    target = edit(tmp_path, provider)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        register(ws)
        _, response = review(ws, chat)
        if reason == "switch":
            ws.send('{"type":"chat:session:new","request_id":"away"}')
        elif reason == "stop":
            ws.send(json.dumps({"type": "cancel", "session_id": chat, "run_id": response["run_id"],
                                "admission_id": response["admission_id"]}))
        elif reason == "change":
            target.write_text("replacement from user")
            answer(ws, response, True)
        elif reason == "decline":
            answer(ws, dict(response, approved=False), True)
        else:
            key = "preview_digest" if reason == "digest" else "admission_id"
            answer(ws, {**response, key: "stale"}, False)
        frame(ws, "run:settled", run_id=response["run_id"])
        answer(ws, response, False)
        if reason == "stop":
            assert len(provider.calls) == 1
        else:
            proof = worker_reply(provider)
            assert "approved fixture" not in proof["text"]
            assert "private line" not in json.dumps(provider.calls)
        assert target.read_text() == ("replacement from user" if reason == "change" else "before\nprivate line\n")
        assert not (tmp_path / "marker.txt").exists()
        host.shutdown()


def test_no_reviewer_and_lost_connection_do_not_imply_consent(tmp_path, provider):
    target = edit(tmp_path, provider)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            submit(ws, chat, "unregistered", "not registered")
            finish(ws, chat, "unregistered")
            assert not (tmp_path / "marker.txt").exists()
            register(ws)
            _, response = review(ws, chat)
        with host.ws() as other:
            assert native_session(other) == chat
            register(other)
            answer(other, response, False)
        host.shutdown()
    assert not (tmp_path / "marker.txt").exists() and target.read_text().startswith("before")

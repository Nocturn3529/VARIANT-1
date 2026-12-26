"""Native transcript ownership and context tools against isolated sessions."""

import hashlib
import json

import pytest

from tests.host.test_host import BINARY, finish, frame, native_session, provider, running, submit, worker_reply
from tests.chat.test_input import send

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def context(ws, chat, operation, allowed=True, **kw):
    ws.send(json.dumps({"type": "external-context:request", "request_id": operation, "operation": operation,
                        "chat_id": chat, **kw}))
    result = frame(ws, "external-context:result", operation=operation, request_id=operation, ok=allowed)
    if not allowed:
        assert "result" not in result
        return
    return result["result"]


def test_scoped_frozen_context_across_appends_and_restart(tmp_path, tmp_path_factory, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        first = native_session(ws)
        assert host.call("GET", "/health").json()["execution"]["durable_cursor_replay"]
        submit(ws, first, "ticket", "first fixture Δ")
        finish(ws, first, "ticket")
        view = context(ws, first, "capture")
        assert view["status"]["counts"]["message"] == 2
        key = view["view_id"]
        found = context(ws, first, "search", view_id=key, query="fixture")
        record = found["items"][0]["source_id"]
        assert "first fixture Δ" in context(ws, first, "expand", view_id=key, source_id=record)["text"]
        path = tmp_path_factory.mktemp("exports") / "context-Δ.md"
        args = dict(view_id=key, path=str(path), format="markdown")
        context(ws, first, "export", False, **args)
        context(ws, first, "export", False, user_initiated=True, approved_path=str(tmp_path / "other"), **args)
        args.update(user_initiated=True, approved_path=str(path))
        with host.ws(f"&view_role=detached_chat&view_chat_id={first}") as detached:
            frame(detached, "hello")
            context(detached, first, "export", False, **args)
        assert not path.exists()
        receipt = context(ws, first, "export", **args)
        assert receipt["sha256"] == hashlib.sha256(path.read_bytes()).hexdigest()
        assert "first fixture Δ" in path.read_text(encoding="utf-8")
        context(ws, first, "export", False, **args)
        context(ws, first, "export", False, overwrite=True, **args)
        assert receipt["sha256"] == hashlib.sha256(path.read_bytes()).hexdigest()
        submit(ws, first, "second", "later")
        finish(ws, first, "second")
        assert not context(ws, first, "search", view_id=key, query="later")["items"]
        assert context(ws, first, "refresh", view_id=key)["status"]["counts"]["message"] == 4
        ws.send('{"type":"chat:session:new","request_id":"next"}')
        other = frame(ws, "chat:session")["session"]["id"]
        context(ws, first, "read", False, view_id=key)
        context(ws, other, "expand", False, view_id=key, source_id=record)
        assert context(ws, other, "views")["items"] == []
        host.shutdown()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == other
        send(ws, first, "chat:session:switch", "old", id=first)
        frame(ws, "chat:session")
        assert "first fixture Δ" in context(ws, first, "expand", view_id=key, source_id=record)["text"]
        assert len(provider.calls) == 2
        host.shutdown()


def test_live_session_context_uses_matching_kernel_turn(tmp_path, provider):
    provider.tool = {"category":"operate","code":"""
v = session.context()
assert v.status()['counts']['message'] >= 1
row = v.read(limit=1)['items'][0]
print(v.expand(source_id=row['source_id'])['text'])
assert v.search(query='fixture')['items']
"""}
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        submit(ws, chat, "run", "fixture written by user")
        finish(ws, chat, "run")
        response = worker_reply(provider)
        assert response["status"] == "ok", response["text"]
        assert "fixture written by user" in response["text"]
        assert "<variant1_current_context>" not in response["text"]
        host.shutdown()


def test_child_report_bound_to_assignment_and_parent_only(tmp_path, provider):
    child = {"category": "operate", "code": """
session.report_outcome(status='completed',summary='child fixture',evidence_refs=['fixture'])
print('child-only evidence Ω')
"""}
    parent = {"category": "operate", "code": """
t = children.spawn(task='delegated fixture',name='first')
assert children.wait(targets=[t],timeout_s=6)['updates']
state = t.inspect()
assert state['reported_text'] == 'Answer from test-A'
print(state['outcome'])
assert state['outcome']['basis'] == 'agent_report'
assert state['outcome']['evidence_refs'] == ['fixture']
assert not state['outcome']['independently_verified']
"""}
    provider.tool = lambda user: child if user == "delegated fixture" else parent
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "parent", "assign")
        finish(ws, sid, "parent")
        result = worker_reply(provider)
        assert result["status"] == "ok", result["text"]
        assert "child fixture" in result["text"]
        roster = context(ws, sid, "children")
        item, = roster["items"]
        assert item["status"] == "completed"
        view = context(ws, sid, "capture", child_id=item["child_id"])
        assert view["status"]["counts"].get("cell", 0) > 0
        found = context(ws, sid, "search", view_id=view["view_id"], query="child-only evidence")
        cell, = found["items"]
        assert cell["source_id"].startswith("cell:")
        lookup = dict(view_id=view["view_id"], source_id=cell["source_id"], part="text")
        assert "child-only evidence Ω" in context(ws, sid, "expand", **lookup)["text"]
        ws.send('{"type":"chat:session:new","request_id":"other"}')
        other = frame(ws, "chat:session")["session"]["id"]
        assert not context(ws, other, "children")["items"]
        context(ws, other, "capture", False, child_id=item["child_id"])
        context(ws, other, "expand", False, **lookup)
        host.shutdown()

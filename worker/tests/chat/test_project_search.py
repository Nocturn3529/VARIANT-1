"""Only the active main connection can explicitly search a bound project."""

import json
import uuid

import pytest

from tests.chat.test_deletion_review import deleted, selected, step
from tests.host.test_host import BINARY, finish, frame, native_session, provider, running, submit
from tests.host.test_windows import pinned
from tests.tools.test_project_rebind import choose

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def bound(ws, sid, root):
    assert choose(ws, sid, root)["ok"]
    ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
    session = frame(ws, "chat:session")["session"]
    assert session["id"] == sid
    return {"type": "chat:search:project", "version": 1, "query": "needle", "limit": 1,
            "session_id": sid, "expected_branch_id": session["branch_id"],
            "project_revision": session["project_revision"]}


def page(ws, request, *, reject=False, **overrides):
    key = str(uuid.uuid4())
    ws.send(json.dumps({**request, "request_id": key, **overrides}))
    if reject:
        reply = frame(ws, "error", request_id=key)
        assert "items" not in reply
        return
    reply = frame(ws, "chat:search:project:results", request_id=key)
    assert reply["session_id"] == request["session_id"] and reply["version"] == 1
    assert reply["branch_id"] == request["expected_branch_id"]
    assert reply["project_revision"] == request["project_revision"]
    return reply


def test_project_selection_precedes_paging_and_rechecks_ownership_and_deletion(tmp_path, provider):
    project, elsewhere = tmp_path / "selected", tmp_path / "foreign"
    project.mkdir()
    elsewhere.mkdir()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        first = native_session(ws)
        saved = []
        for index, root in enumerate([project, project, elsewhere]):
            sid = first
            if index:
                ws.send(json.dumps({"type": "chat:session:new", "request_id": f"new{index}"}))
                sid = frame(ws, "chat:session")["session"]["id"]
            saved.append(bound(ws, sid, root))
            submit(ws, sid, f"case{index}", f"needle {index}")
            finish(ws, sid, f"case{index}")
        request = saved[0]
        page(ws, request, reject=True)  # The socket is viewing the other project.
        selected(ws, first)
        one = page(ws, request)
        assert one["next_offset"] == 1
        two = page(ws, request, offset=one["next_offset"])
        assert two["next_offset"] is None
        for hit, row, text in [(one, saved[1], "needle 1"), (two, saved[0], "needle 0")]:
            item, = hit["items"]
            assert item["session_id"] == row["session_id"]
            assert item["branch_id"] == row["expected_branch_id"]
            assert item["snippet"] == text and item["role"] == "user" and item["node_id"]
        for bad in [dict(root=str(elsewhere)), dict(version=2), dict(offset=500),
                    dict(expected_branch_id=saved[1]["expected_branch_id"]), dict(limit=0)]:
            page(ws, request, reject=True, **bad)
        assert page(ws, request, query="nohits")["items"] == []
        with host.ws(pinned(first)) as child:
            assert "project_search_version" not in frame(child, "hello")
            page(child, request, reject=True)
        selected(ws, saved[1]["session_id"])
        deleted(ws, step(ws, saved[1]["session_id"]))
        selected(ws, first)
        last = page(ws, request)
        assert last["items"][0]["session_id"] == first and last["next_offset"] is None
        bound(ws, first, elsewhere)
        page(ws, request, reject=True)
        assert len(provider.calls) == 3

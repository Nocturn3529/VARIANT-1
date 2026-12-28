"""Project notes are user-authored, owned by one source and never supplied implicitly."""

import json
import uuid

import pytest

from tests.chat.test_deletion_review import deleted, selected, step
from tests.chat.test_project_search import bound
from tests.host.test_host import BINARY, finish, frame, native_session, provider, running, submit
from tests.host.test_windows import pinned


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
ENTRY = {"kind": "task", "title": "Audit refunds", "body": "private-note-23d672",
         "checks": "Check total against source."}


def note(ws, target, op=None, *, reject=False, **override):
    request = {k: v for k, v in target.items() if k not in ("query", "limit")}
    key = str(uuid.uuid4())
    ws.send(json.dumps({**request, "type": "chat:project:notes", "request_id": key,
                        "operation": op or {"action": "list", "offset": 0}, **override}))
    if reject:
        assert "items" not in frame(ws, "error", request_id=key)
        return
    data = frame(ws, "chat:project:notebook", request_id=key)
    assert data["version"] == 1 and data["session_id"] == target["session_id"]
    assert data["branch_id"] == target["expected_branch_id"]
    assert data["project_revision"] == target["project_revision"]
    return data


def save(revision, entry=ENTRY, key=""):
    return {"action": "save", "revision": revision, "id": key, "entry": entry}


def test_project_notebook_rechecks_source_and_never_submits_notes(tmp_path, provider):
    root, other = tmp_path / "one", tmp_path / "two"
    root.mkdir()
    other.mkdir()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        first = native_session(ws)
        a = bound(ws, first, root)
        assert note(ws, a)["items"] == []
        saved = note(ws, a, save(0))
        item, = saved["items"]
        assert saved["revision"] == 1 and item["entry"] == ENTRY
        assert item["session_id"] == first
        note(ws, a, save(0), reject=True)
        with host.ws(pinned(first)) as child:
            assert "project_notes_version" not in frame(child, "hello")
            note(child, a, reject=True)
        ws.send(json.dumps({"type": "chat:session:new", "request_id": "other"}))
        second = frame(ws, "chat:session")["session"]["id"]
        b = bound(ws, second, root)
        note(ws, a, reject=True)
        assert note(ws, b)["items"] == [item]
        for archived in [True, False]:
            ws.send(json.dumps({"type": "chat:session:archive", "id": first, "value": archived}))
            assert note(ws, b)["items"] == ([] if archived else [item])
        note(ws, b, save(0, key=item["id"]), reject=True)
        note(ws, b, {"action": "remove", "revision": 0, "id": item["id"]}, reject=True)
        submit(ws, second, "question", "Which folder?")
        finish(ws, second, "question")
        assert ENTRY["body"] not in json.dumps(provider.calls)
        moved = bound(ws, second, other)
        note(ws, b, reject=True)
        assert note(ws, moved)["items"] == []
        b = bound(ws, second, root)
        assert note(ws, b)["items"] == [item]
        selected(ws, first)
        here = bound(ws, first, other)
        assert not note(ws, here)["items"]
        selected(ws, second)
        assert not note(ws, b)["items"]
        selected(ws, first)
        a = bound(ws, first, root)
        assert note(ws, a)["items"] == [item]
        host.shutdown()

    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        selected(ws, first)
        assert note(ws, a)["items"] == [item]
        revised = {**ENTRY, "body": "Reviewed"}
        changed = note(ws, a, save(1, revised, item["id"]))
        assert changed["items"][0]["entry"] == revised
        remove = {"action": "remove", "revision": 2, "id": item["id"]}
        assert note(ws, a, remove)["items"] == []
        note(ws, a, remove, reject=True)
        note(ws, a, save(3))
        deleted(ws, step(ws, first))
        selected(ws, second)
        assert not note(ws, b)["items"]
        assert len(provider.calls) == 1
        host.shutdown()


def test_notebook_rejects_forged_target_and_pages_without_crossing_projects(tmp_path):
    project = tmp_path / "project"
    project.mkdir()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        a = bound(ws, chat, project)
        for params in ({"version": 2}, {"root": str(tmp_path)}, {"expected_branch_id": "foreign"},
                       {"project_revision": a["project_revision"] + 1}):
            note(ws, a, save(0), reject=True, **params)
        for delta in ({"body": " "}, {"checks": "x" * 1001}, {"kind": "unknown"},
                      {"title": "spoof\u202ereversed"}, {"source": "other"}):
            note(ws, a, save(0, {**ENTRY, **delta}), reject=True)
        for revision in range(17):
            current = note(ws, a, save(revision, {**ENTRY, "title": f"Task {revision}"}))
        assert current["revision"] == 17 and len(current["items"]) == current["next_offset"] == 16
        end = note(ws, a, {"action": "list", "offset": 16})
        assert end["next_offset"] is None
        assert len({item["id"] for item in end["items"] + current["items"]}) == 17
        host.shutdown()

"""A native automation decision belongs to the exact saved task shown for review."""

import json
import re
import sqlite3
from contextlib import closing
from uuid import uuid4

import pytest

from tests.host.test_host import BINARY, automation_result, frame, native_session, provider, running

pytestmark = pytest.mark.skipif(not BINARY, reason="requires a native Rust host")


def _send(ws, action, *, request_id=None, **fields):
    key = str(uuid4()) if request_id is None else request_id
    ws.send(json.dumps({"type": f"automation:{action}", "request_id": key, **fields}))
    return key


def _read(ws):
    return frame(ws, "automations", request_id=_send(ws, "list"))["items"]


def _create(ws, label):
    key = _send(ws, "add", name=label, prompt=f"Report on fixture {label}.", enabled=False,
                trigger={"type": "interval", "seconds": 86400}, create_request_id=str(uuid4()))
    uid = frame(ws, "automation:accepted", request_id=key, action="add")["id"]
    rows = frame(ws, "automations")["items"]
    [added] = [row for row in rows if row["id"] == uid]
    assert added["enabled"] is False
    assert re.fullmatch("[0-9a-f]{64}", added["definition_revision"])
    return added


def _checked(ws, task, action, *, error=None, **fields):
    key = _send(ws, f"checked:{action}", id=task["id"],
                expected_definition=task["definition_revision"], **fields)
    kind = "automation:error" if error else "automation:accepted"
    result = frame(ws, kind, request_id=key, action=action)
    assert result["id"] == task["id"]
    if error:
        assert result["error"] == error
        assert "checked_definition" not in result
    else:
        assert result["checked_definition"] == task["definition_revision"]
    return result


def _jobs(root):
    with closing(sqlite3.connect(root / "data/work/work.sqlite3")) as db:
        return db.execute("SELECT job_id FROM work_job WHERE owner_kind='automation' ORDER BY job_id").fetchall()


def test_second_connection_edit_requires_fresh_review_before_any_work(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as first, host.ws() as other:
        native_session(first)
        assert frame(other, "hello")["automation_revision"] is True
        original = _create(first, "First")
        [seen] = _read(other)
        assert seen["definition_revision"] == original["definition_revision"]
        replacement = "Report on the replacement fixture."
        _checked(other, seen, "update", prompt=replacement)
        [current] = frame(other, "automations")["items"]
        assert current["definition_revision"] != original["definition_revision"]
        path = tmp_path / "config/automations.json"
        before = path.read_bytes()
        assert b"definition_revision" not in before
        for action, fields in (
            ("run", {}), ("update", {"enabled": True}), ("update", {"enabled": False}),
            ("update", {"name": "stale"}), ("remove", {}),
        ):
            _checked(first, original, action, error="automation_definition_changed", **fields)
        assert not provider.calls and not _jobs(tmp_path)
        assert path.read_bytes() == before

        [reviewed] = _read(first)
        assert reviewed["prompt"] == replacement
        accepted = _checked(first, reviewed, "run")
        uid, key = reviewed["id"], accepted["request_id"]
        assert automation_result(first, uid, accepted["job_id"])["status"] == "ok"
        _checked(first, reviewed, "run", request_id=key, error="automation_run_unknown")
        _send(first, "run:get", request_id=key, id=uid)
        receipt = frame(first, "automation:accepted", request_id=key, action="run")
        assert receipt["job_id"] == accepted["job_id"] and "checked_definition" not in receipt
        assert _jobs(tmp_path) == [(accepted["job_id"],)]
        assert len(provider.calls) == 1
        assert provider.calls[0]["messages"][-1]["content"] == replacement


def test_other_rows_do_not_invalidate_review_but_hidden_task_state_does(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        first = _create(ws, "First")
        second = _create(ws, "Second")
        _checked(ws, first, "update", name="Changed", misfire_policy="skip",
                 trigger={"type": "weekly", "time": "10:05", "day": "mon"})
        tasks = frame(ws, "automations")["items"]
        [edited] = [row for row in tasks if row["id"] == first["id"]]
        assert edited["name"] == "Changed" and edited["misfire_policy"] == "skip"
        assert edited["trigger"] == {"type": "weekly", "time": "10:05", "day": "mon"}
        key = _send(ws, "update", id=edited["id"], enabled=False)
        frame(ws, "automation:accepted", action="update", request_id=key)
        tasks = frame(ws, "automations")["items"]
        [paused] = [row for row in tasks if row["id"] == edited["id"]]
        assert paused["enabled"] is edited["enabled"] is False
        assert paused["definition_revision"] != edited["definition_revision"]
        assert "cancellation_epoch" not in paused
        _checked(ws, edited, "remove", error="automation_definition_changed")
        _checked(ws, second, "remove")
        [remaining] = frame(ws, "automations")["items"]
        assert remaining["id"] == first["id"]
        _checked(ws, second, "run", error="automation_definition_changed")
        _checked(ws, paused, "update", enabled=False)
        assert not provider.calls and not _jobs(tmp_path)


def test_partial_approval_and_wrong_verbs_never_reach_legacy_mutations(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        task = _create(ws, "Inert")
        path = tmp_path / "config/automations.json"
        before = path.read_bytes()
        expected = {"expected_definition": task["definition_revision"]}
        for action, fields in (
            ("checked:run", {}), ("checked:remove", {"expected_definition": "A" * 64}),
            ("checked:run", {**expected, "prompt": "new"}),
            ("checked:update", expected), ("checked:update", {**expected, "model_route": {}}),
            ("checked:update", {**expected, "enabled": "false"}),
            ("checked:update", {**expected, "enabled": True, "name": "mixed"}),
            ("checked:update", {**expected, "trigger": {"type": "interval"}}),
            ("checked:update", {**expected, "trigger": {"type": "webhook", "token": "inert"}}),
            ("checked:update", {**expected, "misfire_policy": "unrecognized"}),
            ("run", expected), ("run", {"expected_version": None}), ("run:get", expected),
            ("add", {**expected, "enabled": False}), ("update", {"review_id": "", "enabled": False}),
            ("remove", {"approved": False}), ("remove", {"definition_revision": None}),
            ("remove", {"checked_definition": task["definition_revision"]}),
        ):
            key = _send(ws, action, id=task["id"], **fields)
            assert frame(ws, "automation:error", request_id=key)["error"] == "automation_confirmation_invalid"
        assert not provider.calls and not _jobs(tmp_path)
        assert path.read_bytes() == before


def test_checked_task_actions_are_regular_main_only(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        task = _create(ws, "Restricted")
        choice = {"id": task["id"], "expected_definition": task["definition_revision"]}
        with host.ws("&view_role=detached_chat&view_chat_id=" + sid) as pinned:
            assert frame(pinned, "hello")["automation_revision"] is False
            key = _send(pinned, "checked:run", **choice)
            assert frame(pinned, "automation:error", request_id=key)["error"] == "main_deck_required"
    with running(tmp_path, mode="native-trial") as trial, trial.ws() as ws:
        assert frame(ws, "hello")["automation_revision"] is False
        [visible] = _read(ws)
        assert visible["id"] == task["id"] and "definition_revision" not in visible
        for action in ("run", "update", "remove"):
            key = _send(ws, f"checked:{action}", **choice)
            assert frame(ws, "automation:error", request_id=key)["error"] == "trial_profile"
        assert not provider.calls and not _jobs(tmp_path)


def test_checked_event_text_edit_keeps_trigger_and_never_executes(tmp_path, provider):
    path = tmp_path / "config/automations.json"
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        key = _send(ws, "add", name="Original", prompt="First", enabled=False,
                    trigger={"type": "webhook"}, create_request_id=str(uuid4()))
        frame(ws, "automation:accepted", action="add", request_id=key)
        [row] = frame(ws, "automations")["items"]
        assert row["webhook_text_editable"] is True and row["webhook_token"]
        original = json.loads(path.read_bytes())
        for fields in ({"enabled": True}, {"misfire_policy": "skip"},
                       {"trigger": {"type": "interval", "seconds": 1800}}):
            _checked(ws, row, "update", error="automation_confirmation_invalid", **fields)
        assert json.loads(path.read_bytes()) == original
        _checked(ws, row, "update", name="Edited", prompt="Updated instructions")
        [edited] = frame(ws, "automations")["items"]
        assert edited["webhook_token"] == row["webhook_token"]
        assert edited["enabled"] is False and edited["prompt"] == "Updated instructions"
        assert edited["definition_revision"] != row["definition_revision"]
        _checked(ws, row, "update", prompt="Stale", error="automation_definition_changed")
        assert not provider.calls and not _jobs(tmp_path)

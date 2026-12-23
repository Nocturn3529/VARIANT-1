"""Reproduce a worker selection change in an offline profile and review it through the native host."""

import json
import re
import sqlite3
from contextlib import closing

import pytest

from tests.desktop_profile_fixture import read_selection, select_assignment
from tests.host.test_host import BINARY, automation_result, frame, native_session, provider, running

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


def request(ws, task, action, ticket, response="automation:accepted", **fields):
    ws.send(json.dumps({"type": f"automation:{action}", "id": task, "request_id": ticket, **fields}))
    return frame(ws, response, request_id=ticket)


def test_disabled_task_requires_live_review_after_a_python_selection_change(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        task = request(ws, "", "add", "create", create_request_id="task", name="Local",
                       prompt="No effects", trigger={"type": "interval", "seconds": 3600})["id"]
        host.shutdown()
    prior = select_assignment(tmp_path, task, "build")
    assert prior["mount_revision"] == 1
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        job = request(ws, task, "run", "manual")["job_id"]
        assert automation_result(ws, task, job)["status"] == "ok"
        request(ws, task, "update", "disable", enabled=False)
        host.shutdown()
    assert len(provider.calls) == 1
    guidance = provider.calls[0]["messages"][0]["content"].split("This automation worker", 1)[1]
    assert "Current category is build." in guidance and "tools.read_file" in guidance
    assert all(alias not in guidance for alias in ("children.", "ask_user", "session.report_outcome", "peers."))
    changed = select_assignment(tmp_path, task, "explore")
    assert changed["mount_revision"] == 2

    def preview(ws, ticket):
        result = request(ws, task, "worker:review", ticket, "automation:worker:reviewed")
        assert result["id"] == task and re.fullmatch("[0-9a-f]{48}", result["review_id"])
        assert result["expires_in_ms"] == 30000
        assert result["review"] == {
            "schema": "variant1.worker-review.v1", "runtime_id": f"worker:automation:{task}",
            "previous_category_id": "build", "previous_mount_revision": 1,
            "legacy_category_id": "explore", "legacy_mount_revision": 2,
            "selected_category_id": "explore", "mount_revision": 2, "source": "legacy",
        }
        assert "proof" not in result
        return result["review_id"]

    def confirm(ws, ticket, nonce, *, success=False, **extra):
        event = "automation:worker:confirmed" if success else "automation:error"
        reply = request(ws, task, "worker:confirm", ticket, event, review_id=nonce, confirmed=True, **extra)
        assert reply["id"] == task
        if success:
            assert reply["review_id"] == nonce
        else:
            assert reply["error"] == "worker_review_unavailable"

    with running(tmp_path, mode="native") as host, host.ws() as first, host.ws() as other:
        sid = native_session(first)
        native_session(other)
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as pinned:
            frame(pinned, "hello")
            refusal = request(pinned, task, "worker:review", "pinned", "automation:error")
            assert refusal["error"] == "main_deck_required"
        row = request(first, task, "list", "initial", "automations")["items"][0]
        assert not row["enabled"] and row["runtime"]["worker_review_available"]
        proof = preview(first, "disabled")
        request(other, task, "update", "activate", enabled=True)
        confirm(first, "active", proof)
        request(first, task, "worker:review", "active-check", "automation:error")
        request(other, task, "update", "deactivate", enabled=False)
        proof = preview(first, "idle")
        with closing(sqlite3.connect(tmp_path / "data/work/work.sqlite3")) as work:
            with work:
                assert work.execute(
                    "UPDATE work_job SET status='paused' WHERE job_id=? AND status='succeeded'", (job,)
                ).rowcount == 1
            confirm(first, "paused", proof)
            request(first, task, "worker:review", "blocked", "automation:error")
            with work:
                work.execute("UPDATE work_job SET status='succeeded' WHERE job_id=?", (job,))
        proof = preview(first, "check")
        confirm(other, "elsewhere", proof)
        request(other, task, "update", "rename", name="Changed")
        confirm(first, "changed", proof)
        confirm(first, "consumed", proof)
        proof = preview(first, "invalid")
        confirm(first, "extended", proof, category="operate")
        confirm(first, "denied", proof)
        proof = preview(first, "again")
        first.close()
        confirm(other, "reconnect", proof)
        proof = preview(other, "accept")
        confirm(other, "commit", proof, success=True)
        confirm(other, "repeat", proof)
        request(other, task, "worker:review", "no-drift", "automation:error")
        host.shutdown()

    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        row = request(ws, task, "list", "restored", "automations")["items"][0]
        assert not row["enabled"] and row["name"] == "Changed"
        assert row["runtime"]["assignment_state"] == "pinned"
        assert row["runtime"]["selected_category_id"] == "explore"
        assert not row["runtime"].get("worker_review_available")
        assert row["runtime"]["kernel"]["state"] == "absent"
        host.shutdown()
    assert len(provider.calls) == 1
    assert read_selection(tmp_path, task) == changed

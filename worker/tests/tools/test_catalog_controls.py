"""Exercise explicit catalog changes with a private host, real workers and a loopback provider."""

from contextlib import closing
from hashlib import sha256
import json
import secrets
import sqlite3

import pytest

from tests.chat.test_input import fence, queue, send
from tests.host.test_windows import moved, open_window, pinned
from tests.host.test_host import (
    BINARY, finish, frame, native_session, provider, running, runtime_status, submit,
    toggle_mutation, worker_reply,
)

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def catalog(ws):
    request = secrets.token_hex(8)
    ws.send(json.dumps({"type": "tools:get", "request_id": request}))
    return frame(ws, "tools", request_id=request)["catalog"]


def control(ws, sid, state, action, *, ok=False, **changes):
    request = secrets.token_hex(8)
    operation = f"chat:runtime:catalog:{action}"
    args = {
        "type": operation, "request_id": request, "confirmed": True, "id": sid,
        "expected_generation": state["control_generation"],
        "expected_mount_revision": state["mount_revision"],
        "target_release_id": state["current_catalog_release_id"],
        "expected_release_id": state["catalog_release_id"],
    }
    args.update(changes)
    ws.send(json.dumps(args))
    outcome = "done" if ok else "rejected"
    result = frame(ws, f"{operation}:{outcome}", request_id=request)
    assert result["id"] == sid
    if ok:
        return result["result"]
    assert result["retryable"] is False and result["may_have_applied"] is False, result
    return result["error"]


def previous_layout(profile, sid, release):
    path = profile / "data" / "astb" / "kernel-mounts.sqlite3"
    assert path.exists()
    with sqlite3.connect(path) as db:
        source, = db.execute("SELECT source FROM catalog_layouts WHERE release_id=?", (release,)).fetchone()
        layout = json.loads(source)
        layout["bindings"][0]["binding"]["schema_revision"] = "catalog-test-previous"
        body = json.dumps(layout, separators=(",", ":"), sort_keys=True, ensure_ascii=False).encode()
        prior = f"astb.catalog.{sha256(body).hexdigest()[:24]}.v0"
        db.execute("INSERT INTO catalog_layouts(release_id,source) VALUES(?,?)", (prior, body))
        assert db.execute(
            "UPDATE mounts SET catalog_release_id=? WHERE chat_id=? AND catalog_release_id=?",
            (prior, sid, release),
        ).rowcount
    db.close()
    return prior


def test_catalog_rebase_requires_idle_main_owner_and_exact_revisions(tmp_path, provider):
    provider.tool = {"category": "build", "code": "print('mounted')"}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            toggle_mutation(ws, sid, True, 0, "done")
            submit(ws, sid, "bind", "bind")
            finish(ws, sid, "bind")
            assert worker_reply(provider)["status"] == "ok"
            state = catalog(ws)
            assert state["selected_category_id"] == "build"
            assert state["idle_reset_supported"] is True
            assert control(ws, sid, state, "reset", expected_generation=0) == "invalid_catalog_request"
            assert catalog(ws)["mount_revision"] == state["mount_revision"]
        host.shutdown()
    prior = previous_layout(tmp_path, sid, state["catalog_release_id"])
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            stale = catalog(ws)
            assert stale["rebase_required"] and stale["catalog_release_id"] == prior
            assert not stale["idle_reset_supported"]
            assert not any(row["enabled"] for row in stale["catalog_index"])
            assert control(ws, sid, stale, "rebase", confirmed=False) == "invalid_catalog_request"
            assert control(ws, sid, stale, "rebase", chat_id="other") == "catalog_owner_required"
            assert control(ws, sid, stale, "rebase", expected_generation=99999) == "stale_catalog"
            assert control(ws, sid, stale, "rebase", expected_mount_revision=99999) == "stale_catalog"
            assert control(ws, sid, stale, "rebase", target_release_id="forged") == "stale_catalog"
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
                frame(detached, "hello")
                assert control(detached, sid, stale, "rebase") == "catalog_owner_required"
            assert catalog(ws) == stale
            changed = control(ws, sid, stale, "rebase", ok=True)
            assert changed["changed"] and changed["rebased_from"] == prior
            assert changed["mount_revision"] == stale["mount_revision"] + 1
            assert control(ws, sid, stale, "rebase") == "stale_catalog"
            new = catalog(ws)
            assert not new["rebase_required"] and new["selected_category_id"] is None
            assert new["catalog_release_id"] == state["catalog_release_id"]
            assert new["mutation_enabled"] and not new["active_slots"]
            assert runtime_status(ws, sid)["kernel"]["state"] == "absent"
            reset = control(ws, sid, new, "reset", ok=True)
            assert reset["mount_revision"] == new["mount_revision"] + 1
            assert control(ws, sid, new, "reset") == "stale_catalog"
        host.shutdown()


def test_catalog_changes_cannot_overtake_a_running_turn(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        state = catalog(ws)
        submit(ws, sid, "wait", "hold")
        frame(ws, "start", ticket_id="wait")
        try:
            assert provider.hold.wait(4)
            assert control(ws, sid, state, "reset") == "session_busy"
        finally:
            provider.release.set()
        frame(ws, "run:settled", session_id=sid)
        assert runtime_status(ws, sid)["kernel"]["state"] == "absent"


@pytest.mark.parametrize("repair", [False, True])
def test_catalog_update_keeps_parked_tickets_and_never_continues_them(tmp_path, provider, repair):
    provider.tool = {"category": "build", "code": "print('mounted')"}
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        if repair:
            toggle_mutation(ws, sid, True, 0, "done")
        submit(ws, sid, "mount", "bind")
        finish(ws, sid, "mount")
        assert worker_reply(provider)["status"] == "ok"
        provider.tool = None
        submit(ws, sid, "root", "hold")
        start = frame(ws, "start", ticket_id="root")
        try:
            assert provider.hold.wait(4)
            queue(ws, sid, start, "discard", "steer")
            queue(ws, sid, start, "later", "follow_up")
            send(ws, sid, "cancel", "stop", **fence(start))
            frame(ws, "cancelling", accepted=True)
            frame(ws, "run:settled", status="cancelled")
        finally:
            provider.release.set()
        state = catalog(ws)
        host.shutdown()
    calls = len(provider.calls)
    if repair:
        with closing(sqlite3.connect(tmp_path / "data/astb/astb.sqlite3")) as db, db:
            assert db.execute("UPDATE astb_chat_runtime SET mutation_authority_revision=2,"
                              "mutation_write_enabled=0 WHERE chat_id=?", (sid,)).rowcount == 1
    else:
        previous_layout(tmp_path, sid, state["catalog_release_id"])
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        stale = catalog(ws)
        reason = stale["rebase_hint"]["reason"]
        assert reason == ("legacy_catalog_changed" if repair else "stale_catalog_release")

        def snapshot():
            send(ws, sid, "chat:queue:get", "check")
            return frame(ws, "chat:queue_snapshot", request_id="check")

        def review(parked, **overrides):
            expected = {"revision": parked["revision"],
                        "tickets": [row["ticket_id"] for row in parked["items"]], **overrides}
            request = secrets.token_hex(8)
            ws.send(json.dumps({"type": "tools:get", "chat_id": sid,
                                "request_id": request, "parked_queue": expected}))
            result = frame(ws, "tools", request_id=request)
            proof = result.get("parked_review")
            if proof:
                assert proof["queue"] == expected and proof["review_id"]
            return proof

        def change(proof, *, ok=False, sock=ws):
            return control(sock, sid, stale, "rebase", ok=ok, parked_review=proof,
                           expected_rebase_reason=reason)

        parked = snapshot()
        assert [row["state"] for row in parked["items"]] == ["parked", "parked"]
        send(ws, sid, "chat:queue:continue", "blocked", expected_revision=parked["revision"],
             ticket_id="later")
        frame(ws, "chat:queue_result", accepted=False,
              error="catalog_repair_required" if repair else "catalog_update_required")
        assert snapshot() == parked
        assert control(ws, sid, stale, "rebase", expected_rebase_reason=reason) == "stale_queue_revision"
        assert review(parked, tickets=["later"]) is None
        assert review(parked, revision=parked["revision"] + 1) is None
        proof = review(parked)
        assert proof is not None and "discard" in proof["queue"]["tickets"]
        with host.ws() as other:
            assert native_session(other) == sid
            assert change(proof, sock=other) == "stale_catalog"
            send(other, sid, "chat:queue:remove", "remove", ticket_id="discard",
                 expected_revision=parked["revision"])
            frame(other, "chat:queue_result", accepted=True)
        assert change(proof) == "stale_queue_revision"
        retained = snapshot()
        assert retained["items"] == [parked["items"][1]]
        proof = review(retained)
        with host.ws(pinned(sid, view_handoff=1)) as child:
            key = open_window(child, sid)
            moved(ws, child, sid, key)
            moved(child, ws, sid, key, "return", "back")
        assert change(proof) == "stale_catalog"
        proof = review(retained)
        assert change(dict(proof, mutation_revision=9999)) == "stale_catalog"
        assert change(proof) == "stale_catalog"
        proof = review(retained)
        with closing(sqlite3.connect(tmp_path / "data/work/work.sqlite3")) as work, work:
            work.execute("INSERT INTO chat_goal(goal_id,chat_id,status,objective,created_at,updated_at) "
                         "VALUES('demo',?,'paused','hold',1,1)", (sid,))
        assert change(proof) == "stale_catalog"
        proof = review(retained)
        with closing(sqlite3.connect(tmp_path / "data/work/work.sqlite3")) as work, work:
            work.execute("UPDATE chat_goal SET version=version+1 WHERE chat_id=?", (sid,))
        assert change(proof) == "stale_catalog"
        assert control(ws, sid, stale, "rebase", confirmed=False,
                       parked_review=review(retained), expected_rebase_reason=reason) == "invalid_catalog_request"
        assert catalog(ws) == stale
        proof = review(retained)
        receipt = change(proof, ok=True)
        assert receipt["parked_review"] == proof and receipt["changed"] is True
        if repair:
            assert receipt["mutation_evidence_preserved"] and not receipt["mutation_state_discarded"]
        assert change(proof) == "stale_catalog"
        updated = catalog(ws)
        assert not updated["rebase_required"]
        assert control(ws, sid, updated, "reset") == "stale_queue_revision"
        assert snapshot() == retained and len(provider.calls) == calls
        send(ws, sid, "chat:queue:continue", "resume", expected_revision=retained["revision"],
             ticket_id="later")
        frame(ws, "chat:queue_result", accepted=True)
        finish(ws, sid, "later")
        assert not snapshot()["items"] and len(provider.calls) == calls + 1
        host.shutdown()


def test_catalog_refuses_goal_or_mixed_queue_even_without_a_turn(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "root", "bind")
        finish(ws, sid, "root")
        state = catalog(ws)
        with closing(sqlite3.connect(tmp_path / "data/work/work.sqlite3")) as work, work:
            work.execute("INSERT INTO chat_goal(goal_id,chat_id,status,objective,created_at,updated_at) "
                         "VALUES('example',?,'active','hold',1,1)", (sid,))
        assert control(ws, sid, state, "reset") == "session_busy"
        with closing(sqlite3.connect(tmp_path / "data/work/work.sqlite3")) as work, work:
            work.execute("UPDATE chat_goal SET status='paused',version=version+1 WHERE chat_id=?", (sid,))
        with closing(sqlite3.connect(tmp_path / "data/astb/astb.sqlite3")) as db, db:
            for token, status in [("saved", "parked"), ("waiting", "queued")]:
                db.execute("INSERT INTO astb_input_ticket(ticket_id,chat_id,delivery,text,state,created_at,updated_at) "
                           "VALUES(?,?,'follow_up','hold',?,1,1)", (token, sid, status))
        assert control(ws, sid, state, "reset") == "session_busy"
        assert catalog(ws) == state
        host.shutdown()


@pytest.mark.parametrize("writable", [True, False])
def test_confirmed_idle_reset_preserves_python_and_revokes_old_tools(tmp_path, provider, writable):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        toggle_mutation(ws, sid, True, 0, "done")

        def cell(ticket, source):
            provider.tool = {"category": "build", "code": source}
            submit(ws, sid, ticket, "run local check")
            finish(ws, sid, ticket)
            result = worker_reply(provider)
            assert result["status"] == "ok", result["text"]
            return result

        cell("load", """
import os
resident_value = {"pid": os.getpid(), "n": 54}
def local_sum(n):
    return n + 7
report = toolbelt.synthesize(local_sum, slot=7, invoke={"n": 2})
assert report["installed"] and report["result"] == 9
old_calculation = tools.local_sum
assert old_calculation(3) == 10
""")
        if not writable:
            toggle_mutation(ws, sid, False, 1, "done")
        state = catalog(ws)
        assert state["idle_reset_supported"] and len(state["active_slots"]) == 1
        kernel = runtime_status(ws, sid)["kernel"]
        assert kernel["state"] == "ready" and kernel["generation"] == state["control_generation"]
        assert control(ws, sid, state, "reset", confirmed=False) == "invalid_catalog_request"
        assert control(ws, sid, state, "reset", expected_generation=kernel["generation"] + 1) == "stale_catalog"
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
            frame(detached, "hello")
            assert control(detached, sid, state, "reset") == "catalog_owner_required"
        reset = control(ws, sid, state, "reset", ok=True)
        assert reset["mutation_reset"]["reset_slots"] == int(writable)
        assert control(ws, sid, state, "reset") == "stale_catalog"
        changed = catalog(ws)
        assert changed["selected_category_id"] is None
        assert len(changed["active_slots"]) == int(not writable)
        assert changed["mutation_enabled"] == writable
        result = cell("verify", """
assert resident_value == {"pid": os.getpid(), "n": 54}
try:
    old_calculation(9)
except Exception:
    pass
else:
    raise AssertionError("the saved proxy was still authorized after reset")
""" + ("assert 'local_sum' not in tools.aliases()\n" if writable else "assert tools.local_sum(9) == 16\n") +
            "print(resident_value['pid'])")
        assert int(result["text"].strip()) == kernel["pid"]
        assert runtime_status(ws, sid)["kernel"]["generation"] == kernel["generation"]


def test_same_release_repair_requires_the_actual_reason_before_disabling_writes(tmp_path, provider):
    provider.tool = {"category": "build", "code": "print('initial')"}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            toggle_mutation(ws, sid, True, 0, "done")
            submit(ws, sid, "bind", "bind")
            finish(ws, sid, "bind")
            assert worker_reply(provider)["status"] == "ok"
            before = catalog(ws)
            assert before["mutation_enabled"] and not before["rebase_required"]
        host.shutdown()

    profile = tmp_path / "data" / "astb" / "astb.sqlite3"
    assert profile.is_file()
    with sqlite3.connect(profile) as db:
        assert db.execute(
            "UPDATE astb_chat_runtime SET mutation_authority_revision=2,mutation_write_enabled=0 "
            "WHERE chat_id=?", (sid,),
        ).rowcount == 1
    db.close()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            stale = catalog(ws)
            assert stale["catalog_release_id"] == before["catalog_release_id"]
            assert stale["mount_revision"] == before["mount_revision"]
            assert stale["rebase_required"] and not stale["idle_reset_supported"]
            reason = stale["rebase_hint"]["reason"]
            assert reason == "legacy_catalog_changed"
            assert control(ws, sid, stale, "rebase") == "stale_catalog"
            assert control(ws, sid, stale, "rebase", expected_rebase_reason="stale_mutation_overlay") == "stale_catalog"
            assert control(ws, sid, stale, "rebase", expected_rebase_reason=True) == "invalid_catalog_request"
            assert control(ws, sid, stale, "reset", expected_rebase_reason=reason) == "invalid_catalog_request"
            assert catalog(ws) == stale
            receipt = control(ws, sid, stale, "rebase", ok=True, expected_rebase_reason=reason)
            assert receipt["legacy_catalog_changed"] and receipt["mutation_evidence_preserved"]
            assert not receipt["mutation_state_discarded"] and receipt["discarded_rows"] == 0
            repaired = catalog(ws)
            assert not repaired["mutation_enabled"] and not repaired["rebase_required"]
            assert repaired["selected_category_id"] is None
            assert repaired["mount_revision"] == stale["mount_revision"] + 1
            assert control(ws, sid, stale, "rebase", expected_rebase_reason=reason) == "stale_catalog"
        host.shutdown()

"""Exercise explicit catalog changes with a private host, real workers and a loopback provider."""

from hashlib import sha256
import json
import secrets
import sqlite3

import pytest

from tests.test_rust_host import (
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
            assert control(ws, sid, state, "reset") == "release_kernel_first"
            assert catalog(ws)["mount_revision"] == state["mount_revision"]
        host.shutdown()
    prior = previous_layout(tmp_path, sid, state["catalog_release_id"])
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            stale = catalog(ws)
            assert stale["rebase_required"] and stale["catalog_release_id"] == prior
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

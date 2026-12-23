"""An idle Python worker is released only on the currently reviewed branch and generation."""

import json
import re
from uuid import uuid4

import pytest

from tests.test_rust_host import BINARY, frame, inventory, native_session, provider, running, submit
from tests.test_rust_host_continuity import execute
from tests.test_rust_host_kernel_controls import control
from tests.test_rust_host_windows import moved, open_window, pinned


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def ready(ws, provider, chat):
    assert execute(ws, provider, chat, "one", "kept=42; print(kept)") == "42"
    row, = inventory(ws)
    assert row["chat_id"] == chat and row["state"] == "ready"
    assert row["busy"] is False and row["queued_cells"] == 0 and not row.get("current_cell")
    assert row["pid"] == row["resources"]["process"]["pid"]
    return dict(pid=row["pid"], generation=row["generation"])


def review(ws, chat, kernel, accepted=True, token=None):
    reply = control(ws, chat, "kernel:release:review", token or uuid4().hex, **kernel)
    assert reply["type"] == "kernel:release:reviewed" and reply["chat_id"] == chat, reply
    assert reply["ok"] is accepted, reply
    if not accepted:
        assert reply["error"] and "review" not in reply
        return None
    result = reply["review"]
    assert result == {**kernel, "review_id": result["review_id"], "chat_id": chat,
                      "schema": "variant1.kernel-release.v1", "history_sequence": result["history_sequence"],
                      "expires_in_ms": 30000}
    assert re.fullmatch("[0-9a-f]{48}", result["review_id"])
    assert result["history_sequence"] > 0
    return result["review_id"]


def confirm(ws, chat, kernel, proof, status=None, token=None, **extra):
    args = {**kernel, "review_id": proof, "approved": status != "declined", **extra}
    reply = control(ws, chat, "kernel:release:confirm", token or uuid4().hex, **args)
    assert reply["type"] == "kernel:release:confirmed" and reply["chat_id"] == chat
    if status:
        assert reply["ok"] is True, reply
        assert reply["result"] == {**kernel, "status": status, "review_id": proof}
    else:
        assert reply["ok"] is False and "result" not in reply and reply["error"], reply


def test_legacy_release_never_treats_an_invalid_or_declined_review_as_permission(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        kernel = ready(ws, provider, chat)
        reply = control(ws, chat, "kernel:release", "mistyped", review_id="invalid",
                        approved=False, generation=kernel["generation"])
        assert reply["ok"] is False, reply
        assert inventory(ws)[0]["pid"] == kernel["pid"]


def test_review_cancel_and_one_confirmed_release_do_not_dispatch_another_turn(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = frame(ws, "hello", kernel_release_review=True)["view_chat_id"]
        ws.send(json.dumps({"type": "chat:session:get", "id": chat}))
        frame(ws, "chat:session")
        kernel = ready(ws, provider, chat)
        proof = review(ws, chat, kernel)
        confirm(ws, chat, kernel, proof, "declined")
        confirm(ws, chat, kernel, proof)
        assert inventory(ws)[0]["pid"] == kernel["pid"]
        proof = review(ws, chat, kernel)
        confirm(ws, chat, kernel, proof, "closed")
        confirm(ws, chat, kernel, proof)
        assert inventory(ws) == []
        assert len(provider.calls) == 2
        host.shutdown()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == chat
        confirm(ws, chat, kernel, proof)
        assert inventory(ws) == []
        assert len(provider.calls) == 2


def test_another_cell_in_the_same_process_retires_release_confirmation(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        kernel = ready(ws, provider, chat)
        proof = review(ws, chat, kernel)
        assert execute(ws, provider, chat, "two", "kept+=1; print(kept)") == "43"
        row, = inventory(ws)
        assert row["pid"] == kernel["pid"] and row["generation"] == kernel["generation"]
        confirm(ws, chat, kernel, proof)
        assert execute(ws, provider, chat, "three", "print(kept)") == "43"
        confirm(ws, chat, kernel, review(ws, chat, kernel), "closed")


def test_wrong_socket_invalid_decisions_and_transfer_round_trip_fail_closed(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as other:
        chat = native_session(ws)
        assert native_session(other) == chat
        kernel = ready(ws, provider, chat)
        for patch in ({"pid": kernel["pid"] + 1}, {"generation": kernel["generation"] + 1},
                      {"pid": True}, {"session_id": chat}):
            review(ws, chat, {**kernel, **patch}, False)
        for patch in ({"approved": "yes"}, {"pid": True}, {"additional": True},
                      {"generation": kernel["generation"] + 1}, {"review_id": "0" * 48}):
            proof = review(ws, chat, kernel)
            confirm(ws, chat, kernel, proof, **patch)
            confirm(ws, chat, kernel, proof)
        reused = review(ws, chat, kernel, token="same")
        confirm(ws, chat, kernel, reused, token="same")
        old = review(ws, chat, kernel)
        review(ws, chat, kernel)
        confirm(ws, chat, kernel, old)
        proof = review(ws, chat, kernel)
        confirm(other, chat, kernel, proof)
        with host.ws(pinned(chat, view_handoff=1)) as child:
            key = open_window(child, chat)
            moved(ws, child, chat, key)
            review(child, chat, kernel, False)
            review(other, chat, kernel, False)
            moved(child, ws, chat, key, "return", "back")
        confirm(ws, chat, kernel, proof)
        assert inventory(ws)[0]["pid"] == kernel["pid"]
        confirm(ws, chat, kernel, review(ws, chat, kernel), "closed")


def test_policy_change_and_active_turn_block_previously_reviewed_release(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as other:
        chat = native_session(ws)
        native_session(other)
        kernel = ready(ws, provider, chat)
        proof = review(ws, chat, kernel)
        changed = control(other, chat, "kernel:continuity:set", "policy", expected_revision=0,
                          checkpoint_enabled=False, restore_on_boot=False, generation=kernel["generation"])
        assert changed["type"] == "kernel:accepted", changed
        confirm(ws, chat, kernel, proof)
        proof = review(ws, chat, kernel)
        submit(other, chat, "held", "hold")
        try:
            assert provider.hold.wait(5)
            confirm(ws, chat, kernel, proof)
            review(ws, chat, kernel, False)
        finally:
            provider.release.set()
        frame(other, "done", session_id=chat)
        assert inventory(ws)[0]["pid"] == kernel["pid"]


def test_release_control_is_unavailable_in_trial(tmp_path, provider):
    with running(tmp_path, mode="native-trial") as host, host.ws() as ws:
        chat = frame(ws, "hello", kernel_release_review=False)["view_chat_id"]
        review(ws, chat, {"pid": 100, "generation": 1}, False)
        assert not provider.calls

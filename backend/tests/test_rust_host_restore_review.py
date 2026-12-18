"""Exercise the authenticated handoff from a real Python session to native tools."""

import json
import re
import sqlite3

from tests.test_rust_host import finish, frame, inventory, native_session, provider, running, submit
from tests.test_rust_host_catalog_controls import catalog, control
from tests.test_rust_host_continuity import command, execute, new_chat
from tests.test_rust_host_legacy_checkpoint import seed
from tests.test_rust_host_profile_handoff import open_profile, pytestmark, review


def attempt(ws, sid, provider, marker):
    review(ws, sid, 1)
    prior = len(provider.calls)
    provider.tool = {"category": "build", "code": f"open({str(marker)!r}, 'a').write('!')"}
    submit(ws, sid, "blocked", "Use the saved notebook.")
    run = frame(ws, "start", ticket_id="blocked")["run_id"]
    blocked = frame(ws, "done", run_id=run, durable=True)
    frame(ws, "run:settled", run_id=run)
    assert blocked["status"] == "error", blocked["text"]
    assert marker.read_text() == "x"
    assert len(provider.calls) == prior + 1
    return blocked["text"]


def test_handoff_needs_explicit_checkpoint_review_before_cell_admission(tmp_path, provider, monkeypatch):
    sid, marker = seed(tmp_path, provider, monkeypatch)
    with open_profile(tmp_path, "native", monkeypatch) as (ws, session):
        assert session["id"] == sid
        text = attempt(ws, sid, provider, marker)
        result = command(ws, sid, "continuity.get")
        assert "checkpoint" in text.lower() and "Context → Python" in text, text
        assert result["restore_candidate"]["capsule_ref"] == result["latest_checkpoint"]["capsule_ref"]
        candidate = result["restore_candidate"]
        ref = candidate["capsule_ref"]
        assert candidate == {"reason": "legacy_checkpoint_catalog_mismatch", "generation": 0,
                             "checkpoint_generation": 1, "capsule_ref": ref}
        assert not inventory(ws)
        command(ws, sid, "capsule.restore", generation=0, capsule_ref=ref,
                rejects="checkpoint_review_required")
        calls = len(provider.calls)
        review_row = inspect(ws, sid, ref)
        result = restore(ws, sid, review_row)
        assert result["schema"] == "variant1.checkpoint-restore.v1"
        assert result["chat_id"] == sid and result["capsule_ref"] == ref
        assert result["kernel_generation"] == review_row["target_generation"]
        assert result["lineage_persisted"] is True
        assert result["restored_count"] > 0
        assert result["restored_count"] + result["skipped_count"] == review_row["values"]
        assert "number" not in json.dumps(result)
        restore(ws, sid, review_row, rejects="checkpoint_review_stale")
        assert "restore_candidate" not in command(ws, sid, "continuity.get")
        assert len(provider.calls) == calls and marker.read_text() == "x"
        assert execute(ws, provider, sid, "verify", "print(number['saved'])") == "41"
        assert marker.read_text() == "x"


def inspect(ws, sid, ref):
    result = command(ws, sid, "capsule.inspect", generation=0, capsule_ref=ref, for_recovery=True)
    assert list(result) == ["review"]
    row = result["review"]
    assert set(row) == {
        "schema", "review_id", "reason", "chat_id", "capsule_ref", "checkpoint_generation",
        "generation", "target_generation", "values", "excluded_values", "source_catalog_release_id",
        "target_catalog_release_id", "mount_revision", "workspace_revision", "expires_in_ms",
    }
    assert row["schema"] == "variant1.checkpoint-restore-review.v1"
    assert re.fullmatch("[a-f0-9]{48}", row["review_id"])
    assert row["chat_id"] == sid and row["capsule_ref"] == ref
    assert row["reason"] == "legacy_checkpoint_catalog_mismatch"
    assert row["generation"] == 0 and row["checkpoint_generation"] == 1
    assert row["target_generation"] == 3 and row["expires_in_ms"] == 30_000
    assert row["source_catalog_release_id"] != row["target_catalog_release_id"]
    assert row["values"] > 0 and row["excluded_values"] >= 0
    assert not inventory(ws)
    return row


def restore(ws, sid, review_row, **kwargs):
    return command(ws, sid, "capsule.restore", generation=0, require_compatible=True,
                   capsule_ref=review_row["capsule_ref"], review_id=review_row["review_id"], **kwargs)


def test_checkpoint_confirmation_cannot_follow_another_window_or_chat(tmp_path, provider, monkeypatch):
    sid, marker = seed(tmp_path, provider, monkeypatch)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        attempt(ws, sid, provider, marker)
        calls = len(provider.calls)
        ref = command(ws, sid, "continuity.get")["restore_candidate"]["capsule_ref"]
        first = inspect(ws, sid, ref)
        with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
            frame(detached, "hello")
            assert "restore_candidate" not in command(detached, sid, "continuity.get")
            command(detached, sid, "capsule.inspect", generation=0, capsule_ref=ref,
                    for_recovery=True, rejects="invalid_chat_scope")
            restore(detached, sid, first, rejects="invalid_chat_scope")
        with host.ws() as other:
            assert native_session(other) == sid
            restore(other, sid, first, rejects="checkpoint_review_stale")
        provider.tool = None
        submit(ws, sid, "intervening", "Reply without code")
        finish(ws, sid, "intervening")
        assert len(provider.calls) == calls + 1
        calls += 1
        restore(ws, sid, first, rejects="checkpoint_review_stale")
        first = inspect(ws, sid, ref)
        wrong = dict(first, capsule_ref="artifact://sha256/" + "1" * 64)
        restore(ws, sid, wrong, rejects="checkpoint_review_stale")
        restore(ws, sid, first, rejects="checkpoint_review_stale")
        second = inspect(ws, sid, ref)
        third = inspect(ws, sid, ref)
        assert second["review_id"] != third["review_id"]
        restore(ws, sid, second, rejects="checkpoint_review_stale")
        restore(ws, sid, third, rejects="checkpoint_review_stale")
        fourth = inspect(ws, sid, ref)
        sibling = new_chat(ws)
        assert "restore_candidate" not in command(ws, sid, "continuity.get")
        ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
        frame(ws, "chat:session")
        restore(ws, sid, fourth, rejects="checkpoint_review_stale")
        command(ws, sid, "capsule.fork", capsule_ref=ref, target_chat_id=sibling,
                generation=0, rejects="checkpoint_review_required")
        final = inspect(ws, sid, ref)
        assert len(provider.calls) == calls and not inventory(ws)
    with open_profile(tmp_path, "native", monkeypatch) as (ws, session):
        if session["id"] != sid:
            command(ws, sid, "capsule.inspect", capsule_ref=ref, generation=0,
                    for_recovery=True, rejects="invalid_chat_scope")
            ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
            assert frame(ws, "chat:session")["session"]["id"] == sid
        restore(ws, sid, final, rejects="checkpoint_review_stale")
        assert inspect(ws, sid, ref)["review_id"] != final["review_id"]
        assert not inventory(ws) and marker.read_text() == "x"
        assert len(provider.calls) == calls


def test_checkpoint_review_rechecks_catalog_policy_and_workspace(tmp_path, provider, monkeypatch):
    sid, marker = seed(tmp_path, provider, monkeypatch)
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as other:
        assert native_session(ws) == native_session(other) == sid
        attempt(ws, sid, provider, marker)
        calls = len(provider.calls)
        ref = command(ws, sid, "continuity.get")["restore_candidate"]["capsule_ref"]
        mount = inspect(ws, sid, ref)
        control(other, sid, catalog(other), "reset", ok=True)
        restore(ws, sid, mount, rejects="checkpoint_review_stale")
        old = inspect(ws, sid, ref)
        assert old["mount_revision"] > mount["mount_revision"]
        command(other, sid, "continuity.set", expected_revision=0, checkpoint_enabled=True,
                restore_on_boot=True)
        restore(ws, sid, old, rejects="checkpoint_review_stale")
        workspace = inspect(ws, sid, ref)
        new = tmp_path / "new directory"
        new.mkdir()
        other.send(json.dumps({"type": "chat:project:set", "chat_id": sid, "root": str(new),
                               "request_id": "move"}))
        frame(other, "chat:project:result", request_id="move", ok=True, chat_id=sid)
        restore(ws, sid, workspace, rejects="capsule_incompatible")
        command(ws, sid, "capsule.inspect", generation=0, capsule_ref=ref,
                for_recovery=True, rejects="capsule_incompatible")
        command(ws, sid, "continuity.set", expected_revision=1, restore_on_boot=False)
        assert "restore_candidate" not in command(ws, sid, "continuity.get")
        assert not inventory(ws) and marker.read_text() == "x"
        assert len(provider.calls) == calls


def test_a_newer_durable_generation_revokes_the_checkpoint_before_launch(tmp_path, provider, monkeypatch):
    sid, marker = seed(tmp_path, provider, monkeypatch)
    with open_profile(tmp_path, "native", monkeypatch) as (ws, _):
        attempt(ws, sid, provider, marker)
        calls = len(provider.calls)
        ref = command(ws, sid, "continuity.get")["restore_candidate"]["capsule_ref"]
        approved = inspect(ws, sid, ref)
        with sqlite3.connect(tmp_path / "data/astb/kernel-cells.sqlite3") as db:
            assert db.execute(
                "UPDATE kernel_generation_watermark SET generation=3 WHERE chat_id=? AND generation=2",
                (sid,),
            ).rowcount == 1
        restore(ws, sid, approved, rejects="checkpoint_review_stale")
        assert "restore_candidate" not in command(ws, sid, "continuity.get")
        assert not inventory(ws) and marker.read_text() == "x"
        assert len(provider.calls) == calls

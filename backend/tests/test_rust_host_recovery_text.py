"""Verify exact user text across prior Python snapshot formats on a stopped profile."""

from contextlib import closing
import json
import sqlite3
import zlib

import pytest

from agent_engine.sqlite_snapshot_store import _encode_snapshot
from tests.test_rust_host import BINARY, frame, provider, running, submit
from tests.test_rust_host_input import send
from tests.test_rust_host_legacy_reply import immutable, saved, transcript
from tests.test_rust_host_reply_recovery import LEDGER

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def previous_format(profile, run_id, kind):
    with closing(sqlite3.connect(profile / "data/agent/snapshots.sqlite3")) as db:
        snapshot, payload = db.execute(
            "SELECT snapshot_id, state_blob FROM agent_snapshots WHERE run_id=? "
            "AND completed_node='finalize' AND next_node='end' ORDER BY seq DESC LIMIT 1",
            (run_id,),
        ).fetchone()
        state = json.loads(zlib.decompress(payload))
        row = state["messages"][-2]
        if kind == "missing":
            del state["host_context_extents_revision"]
            del row["variant1_host_context_suffix_chars"]
        else:
            row["variant1_host_context_suffix_chars"] += 1
        _, payload, checksum, _ = _encode_snapshot(state, completed_node="finalize", next_node="end")
        db.execute("UPDATE agent_snapshots SET state_blob=?,payload_sha256=? WHERE snapshot_id=?",
                   (payload, checksum, snapshot))
        db.commit()


@pytest.mark.parametrize("kind", ["current", "missing", "stale"])
def test_original_bound_submission_outlives_missing_or_stale_context(tmp_path, provider, kind):
    sid, start = saved(tmp_path, provider)
    if kind != "current":
        previous_format(tmp_path, start["run_id"], kind)
    with running(tmp_path, mode="adapter") as host, host.ws() as ws:
        notice = frame(ws, "hello")["orphaned_task"]
        assert notice["session_id"] == sid
        assert notice["goal"] == "answer once Ω"
        send(ws, sid, "chat", "recover", resume=True, text="")
        assert frame(ws, "done")["durable"]
        host.shutdown()
    assert transcript(tmp_path) == [("user", "answer once Ω"), ("assistant", "Answer from test-A")]
    assert len(provider.calls) == 1


@pytest.mark.parametrize("kind", ["missing", "stale"])
def test_unverifiable_message_never_commits_or_allocates_a_turn(tmp_path, provider, kind):
    sid, start = saved(tmp_path, provider)
    previous_format(tmp_path, start["run_id"], kind)
    with closing(sqlite3.connect(tmp_path / LEDGER)) as db:
        assert db.execute("UPDATE astb_input_ticket SET submission_fingerprint='' WHERE ticket_id='saved'").rowcount == 1
        db.commit()
    before = immutable(tmp_path)
    with running(tmp_path, mode="adapter") as host, host.ws() as ws:
        assert frame(ws, "hello")["orphaned_task"] is None
        send(ws, sid, "chat", "recover", resume=True, ticket_id="request", text="")
        frame(ws, "chat:rejected", error="recovery_input_unverified", request_id="recover", ticket_id="request")
        submit(ws, sid, "other", "do not replace this reply")
        frame(ws, "chat:rejected", error="transcript_commit_required", ticket_id="other")
        host.shutdown()
    assert not transcript(tmp_path) and immutable(tmp_path) == before
    assert len(provider.calls) == 1
    with closing(sqlite3.connect(tmp_path / LEDGER)) as db:
        assert list(db.execute("SELECT ticket_id FROM astb_input_ticket")) == [("saved",)]

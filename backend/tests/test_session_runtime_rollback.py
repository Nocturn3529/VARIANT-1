"""Python can take explicit custody of unclaimed native input only."""

from contextlib import closing
import json
import sqlite3

import pytest

from session_runtime import BudgetExhausted
from tests.support.conversation_sessions import open_sessions
from tests.test_session_runtime import _runtime


def fixture(tmp_path):
    store = open_sessions(tmp_path / "chats")
    sid = store.create_session()
    registry, repository = _runtime(tmp_path)
    registry.ensure_runtime(sid)
    return store, sid, registry, repository


def native(repo, sid, key, state, *, claimed=False, source="", extra=None):
    proof = {"native_ledger": "test-instance", "queued_for": "old-admission"}
    if claimed:
        proof = {"native_ledger": "test-instance", "chat_id": sid, "ticket_id": key,
                 "run_id": "inflight", "admission_id": "prior", "root": True}
    proof.update(extra or {})
    repo.create_ticket(sid, "review " + key, delivery="follow_up", ticket_id=key, source=source)
    with closing(sqlite3.connect(repo.path)) as db, db:
        db.execute("UPDATE astb_input_ticket SET state=?,proof_json=?,run_id=?,selected_at=?,"
                   "transcript_committed_at=? WHERE ticket_id=?",
                   (state, json.dumps(proof), "inflight" if claimed else "", 1 if claimed else None,
                    2 if claimed and state != "preparing" else None, key))
    return repo.get_ticket(key)


@pytest.mark.asyncio
@pytest.mark.parametrize("state", ["running", "preparing", "parked", "resume_queued", "queued"])
async def test_native_claims_wait_for_the_native_ledger(tmp_path, state):
    store, sid, registry, repo = fixture(tmp_path)
    ticket = native(repo, sid, "started", state, claimed=True)
    store.append_messages(sid, [{"role": "user", "text": ticket.text, "ticket_id": ticket.ticket_id}])
    snapshot = repo.queue_snapshot(sid)
    await registry.startup_reconcile(store)
    assert not registry.promote_recovered_inputs(sid)
    assert not registry.promote_recovered_inputs(sid, delivered=[{"id": ticket.ticket_id}])
    assert not repo.claim_ticket(sid, "follow_up", run_id="new")
    assert not registry.park_queued_input_tickets(sid, reason="unrelated cancel")
    assert not registry.cancel_queued_inputs(sid, reason="unrelated close")
    for action in ("continue", "remove"):
        with pytest.raises(RuntimeError, match="ticket_not_available"):
            repo.queued_ticket_command(sid, ticket.ticket_id, expected_revision=snapshot["revision"], operation=action)
    assert repo.get_ticket(ticket.ticket_id) == ticket
    assert repo.queue_snapshot(sid) == snapshot
    registry.set_budget(sid, {"tokens": 100})
    if ticket.transcript_committed_at:
        with pytest.raises(BudgetExhausted):
            registry.try_reserve_run(sid)
        registry.record_run_usage(sid, "unrelated", {"total_tokens": 1})
        with pytest.raises(BudgetExhausted):
            registry.try_reserve_run(sid)
        registry.record_run_usage(sid, ticket.run_id, {"total_tokens": 10})
    assert registry.try_reserve_run(sid)


@pytest.mark.asyncio
async def test_one_revisioned_decision_transfers_one_never_selected_message(tmp_path):
    store, sid, registry, repo = fixture(tmp_path)
    first = native(repo, sid, "first", "queued")
    second = native(repo, sid, "second", "resume_queued")
    old = repo.queue_snapshot(sid)["revision"]
    await registry.startup_reconcile(store)
    parked = repo.queue_snapshot(sid)
    assert [x["state"] for x in parked["items"]] == ["parked", "parked"]
    assert repo.get_ticket(first.ticket_id).proof == first.proof
    assert not registry.promote_recovered_inputs(sid)
    assert not repo.claim_ticket(sid, "follow_up", run_id="new")
    with pytest.raises(RuntimeError, match="stale_queue_revision"):
        repo.queued_ticket_command(sid, first.ticket_id, expected_revision=old, operation="continue")
    admission = registry.try_reserve_run(sid)
    taken = registry.continue_parked_input(sid, first.ticket_id, expected_revision=parked["revision"],
                                           admission_id=admission)
    assert taken.proof == {"native_origin": first.proof} and taken.state == "preparing"
    assert repo.get_ticket(second.ticket_id).state == "parked"
    with pytest.raises(RuntimeError, match="stale_queue_revision"):
        registry.continue_parked_input(sid, first.ticket_id, expected_revision=parked["revision"],
                                       admission_id=admission)
    assert repo.transition_ticket(first.ticket_id, "running", expected=("preparing",)).state == "running"
    repo.queued_ticket_command(sid, second.ticket_id,
                               expected_revision=repo.queue_snapshot(sid)["revision"], operation="remove")
    assert repo.get_ticket(second.ticket_id).state == "cancelled"


@pytest.mark.asyncio
async def test_old_native_rows_require_trusted_owner_and_exact_queue_proof(tmp_path):
    store, sid, registry, repo = fixture(tmp_path)
    unclaimed = native(repo, sid, "user", "queued")
    others = [
        native(repo, sid, "peer", "queued", source="peer:foreign"),
        native(repo, sid, "goal", "resume_queued", source="goal:submit"),
        native(repo, sid, "opaque", "queued", extra={"other": True}),
        native(repo, sid, "missing", "queued", extra={"native_ledger": ""}),
    ]
    await registry.startup_reconcile(store)
    assert repo.get_ticket(unclaimed.ticket_id).state == "parked"
    assert [repo.get_ticket(t.ticket_id) for t in others] == others
    with closing(sqlite3.connect(repo.path)) as db, db:
        db.execute("UPDATE astb_chat_runtime SET creation_saga_state='child:parent' WHERE chat_id=?", (sid,))
    with pytest.raises(RuntimeError, match="ticket_not_available"):
        repo.queued_ticket_command(sid, unclaimed.ticket_id,
                                   expected_revision=repo.queue_snapshot(sid)["revision"], operation="continue")
    assert repo.get_ticket(unclaimed.ticket_id).state == "parked"

"""Saved budget handoff and durable admission on real local sockets."""

import json
import sqlite3
from contextlib import closing

import pytest

from tests.host.test_host import BINARY, frame, native_session, provider, running, submit
from tests.chat.test_goals import current
from tests.chat.test_input import send
from tests.host.test_usage import wire

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")
PAUSED = "paused_budget_exhausted"


def path(root):
    return root / "data" / "astb" / "astb.sqlite3"


def legacy(root, limits, *, state="ready"):
    with running(root, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
        host.shutdown()
    repo = BudgetFixture(path(root))
    repo.seed(sid, state, limits)
    return sid, repo


class BudgetFixture:
    """Populate and inspect the supported legacy budget columns with the host stopped."""

    def __init__(self, path):
        self.path = path

    def seed(self, chat, state, limits):
        with closing(sqlite3.connect(self.path)) as db, db:
            db.execute("""INSERT INTO astb_chat_runtime(
                chat_id,lifecycle_state,action_surface,provider_tool_schema_revision,graph_revision,
                catalog_release_id,environment_digest,trust_profile,disclosure_profile_id,
                disclosure_profile_revision,created_at,updated_at,continuation_state,budget_limits_json)
                VALUES(?,'active','trusted-local.v1','ipython.portable.v6','chat.ipython.v2',
                       '','','trusted-local.v1','disclosure.topk.v1','1',1,1,?,?)
                ON CONFLICT(chat_id) DO UPDATE SET continuation_state=excluded.continuation_state,
                    budget_limits_json=excluded.budget_limits_json""", (chat, state, json.dumps(limits)))

    def used(self, chat, usage):
        with closing(sqlite3.connect(self.path)) as db, db:
            db.execute("UPDATE astb_chat_runtime SET budget_used_json=? WHERE chat_id=?",
                       (json.dumps(usage), chat))

    def get_runtime(self, chat):
        with closing(sqlite3.connect(self.path)) as db:
            state, limits, used = db.execute(
                "SELECT continuation_state,budget_limits_json,budget_used_json FROM astb_chat_runtime "
                "WHERE chat_id=?", (chat,)).fetchone()
        return state, json.loads(limits), json.loads(used)

    def get_ticket(self, ticket):
        with closing(sqlite3.connect(self.path)) as db:
            row = db.execute("SELECT state FROM astb_input_ticket WHERE ticket_id=?", (ticket,)).fetchone()
            return row[0] if row else None


def runtime(ws, sid):
    send(ws, sid, "chat:runtime:get", "runtime")
    details = frame(ws, "chat:runtime", id=sid, session_id=sid, request_id="runtime")["runtime"]
    send(ws, sid, "chat:session:get", "view", id=sid)
    session = frame(ws, "chat:session")["session"]
    snapshot = session["runtime"]
    assert session["id"] == snapshot["chat_id"] == details["chat_id"] == sid
    for key in ("budget_blocker", "continuation_state", "budget_limits", "budget_used"):
        assert snapshot[key] == details[key]
    return details


def rejected(ws, sid, ticket, code=PAUSED):
    submit(ws, sid, ticket, "do not run")
    reply = frame(ws, "chat:rejected", session_id=sid, request_id=ticket, ticket_id=ticket)
    assert reply["error"] == code and not reply["accepted"]


def run(ws, sid, ticket):
    submit(ws, sid, ticket, "test usage")
    start = frame(ws, "start", session_id=sid, ticket_id=ticket)
    done = frame(ws, "done", run_id=start["run_id"], durable=True, status="ok")
    frame(ws, "run:settled", run_id=start["run_id"])
    return done["receipt"]


@pytest.mark.parametrize(("limits", "state", "used"), [
    ({}, PAUSED, {}),
    ({"tokens": 100}, "ready", {"tokens": 100}),
    ({"cost_usd": 1}, "ready", {"cost_usd": 1.5}),
    ({"wall_time_s": 1.25}, "ready", {"wall_time_s": 1.25}),
    ({"provider_calls": 3}, "ready", {"provider_calls": 3}),
])
def test_paused_or_exhausted_chat_has_no_new_turn_goal_or_effect(tmp_path, provider, limits, state, used):
    sid, repo = legacy(tmp_path, limits, state=state)
    with closing(sqlite3.connect(path(tmp_path))) as db, db:
        db.execute("UPDATE astb_chat_runtime SET budget_used_json=? WHERE chat_id=?",
                   (json.dumps(used), sid))
    before = repo.get_runtime(sid)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            view = runtime(ws, sid)
            assert view["budget_limits"] == limits and view["budget_used"] == used
            assert view["continuation_state"] == state
            assert view["budget_blocker"] == PAUSED
            rejected(ws, sid, "blocked")
            send(ws, sid, "goal:submit", "denied", objective="do not launch")
            frame(ws, "goal:rejected", request_id="denied", reason_code=PAUSED)
            send(ws, sid, "chat:session:get", "read", id=sid)
            assert not frame(ws, "chat:session")["session"]["messages"]
            assert not provider.calls
        host.shutdown()
    assert repo.get_ticket("blocked") is None
    assert repo.get_runtime(sid) == before


def test_prior_charges_limit_new_turns_and_replay_is_free_across_restarts(tmp_path, provider):
    sid, repo = legacy(tmp_path, {"provider_calls": 2, "tokens": 0})
    repo.used(sid, {"provider_calls": 1, "tokens": 99})
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            assert runtime(ws, sid)["budget_blocker"] is None
            receipt = run(ws, sid, "last")
            assert receipt["total_tokens"] == 322 and receipt["llm_calls"] == 1
            updated = runtime(ws, sid)
            assert updated["continuation_state"] == PAUSED
            assert updated["budget_used"] == {"tokens": 421, "provider_calls": 2,
                                               "wall_time_s": receipt["wall_time_s"], "cost_usd": 0}
            rejected(ws, sid, "another")
        host.shutdown()
    record = repo.get_runtime(sid)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            submit(ws, sid, "last", "test usage")
            prior = frame(ws, "chat:execution", ticket_id="last")["submission"]
            assert prior["status"] == "settled" and prior["run_id"] == receipt["run_id"]
            rejected(ws, sid, "new")
            assert len(provider.calls) == 1
        host.shutdown()
    assert repo.get_runtime(sid) == record
    with closing(sqlite3.connect(path(tmp_path))) as db:
        for table in ("astb_budget_charge", "astb_budget_event"):
            assert db.execute(f"SELECT COUNT(*) FROM {table} WHERE chat_id=?", (sid,)).fetchone() == (1,)


@pytest.mark.parametrize("sample", [
    {"input_tokens": 42, "cache_read_input_tokens": 30, "cache_creation_input_tokens": 10},
    {"input_tokens": 42, "cache_read_input_tokens": 30, "cache_creation_input_tokens": 10, "total_tokens": 46},
    {"prompt_tokens": 82, "prompt_tokens_details": {"cached_tokens": 30}, "total_tokens": 86},
])
def test_split_cache_charged_to_each_budget_once(tmp_path, wire, sample):
    raw = {**sample, "output_tokens": 4}
    expected = {"token_volume": 86, "prompt_token_volume": 82}
    sid, repo = legacy(tmp_path, {"tokens": expected["token_volume"]})
    wire.events = [
        {"usage": sample, "choices": [{"index": 0, "delta": {"content": "finished"}}]},
        {"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]},
        {"usage": raw, "choices": []},
        {"usage": raw, "choices": []},
    ]
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            send(ws, sid, "goal:submit", "one", objective="bounded", token_budget=16)
            frame(ws, "goal:accepted", request_id="one")
            observed = frame(ws, "model:request_manifest", outcome="succeeded")["usage"]
            receipt = frame(ws, "run:settled", status="ok")["receipt"]
            assert observed["token_volume"] == expected["token_volume"]
            assert receipt["prompt_tokens"] == expected["prompt_token_volume"]
            assert receipt["cached_input_tokens"] == 30
            assert receipt["total_tokens"] == expected["token_volume"]
            assert receipt["tokens_known"] is True and receipt["llm_calls"] == 1
            goal = current(ws, sid)
            assert goal["status"] == "budget_limited" and goal["tokens_used"] == 56
            view = runtime(ws, sid)
            assert view["budget_used"]["tokens"] == expected["token_volume"]
            assert view["budget_blocker"] == PAUSED
            rejected(ws, sid, "over")
        host.shutdown()
    assert len(wire.requests) == 1
    assert repo.get_runtime(sid)[2]["tokens"] == 86


def test_cancelled_split_cache_preserves_only_measured_tokens(tmp_path, wire):
    wire.block = True
    wire.initial_usage = {"input_tokens": 42, "cache_read_input_tokens": 30, "cache_creation_input_tokens": 10}
    sid, _ = legacy(tmp_path, {"tokens": 1000})
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        send(ws, sid, "goal:submit", "one", objective="pause")
        frame(ws, "goal:accepted", request_id="one")
        owner = frame(ws, "start")
        try:
            frame(ws, "token", run_id=owner["run_id"])
            send(ws, sid, "cancel", "stop", run_id=owner["run_id"], admission_id=owner["admission_id"])
            frame(ws, "cancelling", accepted=True)
            receipt = frame(ws, "run:settled", status="cancelled")["receipt"]
        finally:
            wire.resume.set()
        assert receipt["tokens_known"] is False
        assert receipt["prompt_tokens"] == receipt["total_tokens"] == 82
        assert receipt["completion_tokens"] == 0
        assert current(ws, sid)["tokens_used"] == 52
        view = runtime(ws, sid)
        assert view["budget_used"]["tokens"] == 82 and view["budget_blocker"] == PAUSED
        rejected(ws, sid, "over")
        assert len(wire.requests) == 1
        host.shutdown()


@pytest.mark.parametrize("reported", [True, False])
def test_cloud_cost_uses_measured_price_and_holds_if_missing(tmp_path, wire, reported):
    sid, _ = legacy(tmp_path, {"cost_usd": .0001})
    wire.price = {"cost_in_usd_ticks": 1_000_000} if reported else {}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            receipt = run(ws, sid, "invoice")
            assert receipt["cost_known"] is reported
            assert receipt["cost_usd"] == (.0001 if reported else 0)
            view = runtime(ws, sid)
            assert view["budget_used"]["cost_usd"] == receipt["cost_usd"]
            assert view["budget_blocker"] == PAUSED
            rejected(ws, sid, "over")
        host.shutdown()
    assert len(wire.requests) == 1


@pytest.mark.parametrize("failure", ["astb_run_settlement", "astb_budget_charge"])
def test_unconfirmed_turn_is_never_recharged_or_reissued(tmp_path, provider, failure):
    sid, repo = legacy(tmp_path, {"tokens": 200})
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, closing(sqlite3.connect(path(tmp_path))) as db:
            assert native_session(ws) == sid
            db.execute(f"CREATE TRIGGER lost BEFORE INSERT ON {failure} BEGIN SELECT RAISE(IGNORE); END")
            submit(ws, sid, "interrupted", "test")
            done = frame(ws, "done", ticket_id="interrupted", durable=False)
            frame(ws, "activity", event="run:settlement_unknown", run_id=done["run_id"])
            db.execute("DROP TRIGGER lost")
            rejected(ws, sid, "retry")
            assert len(provider.calls) == 1
        host.shutdown()
    assert repo.get_runtime(sid)[0] == PAUSED
    expected = int(failure == "astb_run_settlement")
    with closing(sqlite3.connect(path(tmp_path))) as db:
        for table in ("astb_budget_charge", "astb_budget_event"):
            assert db.execute(f"SELECT COUNT(*) FROM {table} WHERE chat_id=?", (sid,)).fetchone() == (expected,)


def test_held_followup_does_not_bypass_the_budget_or_consume_a_queue_revision(tmp_path, provider):
    sid, repo = legacy(tmp_path, {"tokens": 1})
    with closing(sqlite3.connect(path(tmp_path))) as db, db:
        db.execute("""INSERT INTO astb_input_ticket(ticket_id,chat_id,delivery,text,state,created_at,updated_at)
                     VALUES('queued',?,'follow_up','old follow-up','parked',1,1)""", (sid,))
    repo.used(sid, {"tokens": 1})
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            send(ws, sid, "chat:queue:get", "read")
            before = frame(ws, "chat:queue_snapshot", request_id="read")
            send(ws, sid, "chat:queue:continue", "resume", expected_revision=before["revision"], ticket_id="queued")
            denied = frame(ws, "chat:queue_result", request_id="resume", accepted=False, error=PAUSED)
            assert denied["queue"]["revision"] == before["revision"]
            assert denied["queue"]["items"] == before["items"]
            assert not provider.calls
        host.shutdown()
    assert repo.get_ticket("queued") == "parked"


@pytest.mark.parametrize(("column", "payload"), [
    ("budget_limits_json", '{"tokens": -1}'),
    ("budget_limits_json", '{"future_limit": 2.0}'),
    ("budget_used_json", '{"provider_calls": "NaN"}'),
    ("budget_used_json", '[]'),
])
def test_invalid_budget_is_never_normalized_into_new_authority(tmp_path, provider, column, payload):
    sid, repo = legacy(tmp_path, {"tokens": 1})
    with closing(sqlite3.connect(path(tmp_path))) as db, db:
        db.execute(f"UPDATE astb_chat_runtime SET {column}=? WHERE chat_id=?", (payload, sid))
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            view = runtime(ws, sid)
            assert view["budget_blocker"] == "invalid_session_budget"
            assert all(view[key] is None for key in ("budget_used", "budget_limits", "continuation_state"))
            rejected(ws, sid, "blocked", "invalid_session_budget")
            assert not provider.calls
        host.shutdown()
    assert repo.get_ticket("blocked") is None
    with closing(sqlite3.connect(path(tmp_path))) as db:
        assert db.execute(f"SELECT {column} FROM astb_chat_runtime WHERE chat_id=?", (sid,)).fetchone() == (payload,)


def test_previously_unlimited_chat_can_charge_cancelled_calls_and_keep_reusing_the_chat(tmp_path, provider):
    from tests.chat.test_input import fence

    sid, repo = legacy(tmp_path, {"tokens": 0, "provider_calls": 0, "cost_usd": 0, "wall_time_s": 0})
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            submit(ws, sid, "started", "hold")
            turn = frame(ws, "start", ticket_id="started")
            assert provider.hold.wait(4)
            try:
                send(ws, sid, "cancel", "stop", **fence(turn))
                cancelled = frame(ws, "run:settled", status="cancelled", run_id=turn["run_id"])
                assert cancelled["receipt"]["llm_calls"] == 1
            finally:
                provider.release.set()
            run(ws, sid, "normal")
            assert runtime(ws, sid)["budget_blocker"] is None
        host.shutdown()
    assert repo.get_runtime(sid)[2]["provider_calls"] == 2

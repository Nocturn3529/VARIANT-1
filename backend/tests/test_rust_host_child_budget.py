"""Offline delegated work against the same per-session ledger on both hosts."""

import json
import sqlite3
from contextlib import closing

import pytest

from session_runtime import BudgetExhausted, SessionRuntimeRegistry
from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit, worker_reply
from tests.test_rust_host_session_budget import PAUSED, legacy, path, rejected, runtime

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


def assignment(provider, twice=False):
    code = """
child = children.spawn(task="single model answer")
assert children.wait(targets=[child], timeout_s=10)["updates"]
"""
    if twice:
        code += """
assert child.inspect()["status"] == "completed"
child = child.restart()
assert children.wait(targets=[child], timeout_s=10)["updates"]
assert child.inspect()["status"] == "completed"
"""
    provider.tool = lambda user: {"category": "operate", "code": code} if user == "delegate" else None


def delegate(ws, sid, provider):
    submit(ws, sid, "first", "delegate")
    finish(ws, sid, "first")
    result = worker_reply(provider)
    assert result["status"] == "ok", result


def charges(root, sid):
    with closing(sqlite3.connect(path(root))) as db:
        return {key: json.loads(raw) for key, raw in db.execute(
            "SELECT run_id,usage_json FROM astb_budget_charge WHERE chat_id=? ORDER BY created_at", (sid,)
        )}


def test_two_generations_charge_their_parent_once_each_across_both_hosts(tmp_path, provider):
    sid, repo = legacy(tmp_path, {"tokens": 1288})
    assignment(provider, twice=True)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        delegate(ws, sid, provider)
        view = runtime(ws, sid)
        assert view["budget_used"]["tokens"] == 1288
        assert view["budget_used"]["provider_calls"] == 4
        assert view["budget_blocker"] == PAUSED
        rejected(ws, sid, "no-more")
        host.shutdown()
    rows = charges(tmp_path, sid)
    assert len(rows) == 3
    first, second, parent = rows
    assert first.startswith("child-rollup:child_") and first.endswith(":1")
    assert second == first[:-1] + "2"
    assert rows[first]["tokens"] == rows[second]["tokens"] == 322
    assert rows[parent]["tokens"] == 644
    registry = SessionRuntimeRegistry(repo)
    snapshot = repo.get_runtime(sid)
    for key in (first, second):
        assert registry.record_run_usage(sid, key, {
            "cost_usd": 0, "llm_calls": 1, "total_tokens": 322, "wall_time_s": rows[key]["wall_time_s"]
        }) == snapshot
    with pytest.raises(BudgetExhausted):
        registry.try_reserve_run(sid)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        submit(ws, sid, "first", "delegate")
        replay = frame(ws, "chat:execution", ticket_id="first")["submission"]
        assert replay["status"] == "settled"
        rejected(ws, sid, "cold")
        host.shutdown()
    assert charges(tmp_path, sid) == rows
    assert len(provider.calls) == 4
    for request in provider.calls[1:3]:
        instruction = request["messages"][0]
        assert instruction["role"] == "system"
        guidance = instruction["content"].split("This child worker uses persistent local Python", 1)[1]
        assert "session.report_outcome" in guidance and "tools.read_file" in guidance
        for absent in ("children.spawn", "ask_user", "tools.apply_patch", "browser.", "peers.", sid):
            assert absent not in guidance


def journal(root, sid):
    with closing(sqlite3.connect(path(root))) as db:
        return db.execute(
            "SELECT state,usage_json FROM native_child_budget WHERE parent_chat_id=?", (sid,)
        ).fetchall()


@pytest.mark.parametrize("blocked_write", ["measured", "charged"])
def test_charge_recovery_never_repeats_child_work(tmp_path, provider, blocked_write):
    sid, repo = legacy(tmp_path, {"tokens": 966})
    assignment(provider)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        with closing(sqlite3.connect(path(tmp_path))) as db, db:
            db.execute(
                f"""CREATE TRIGGER interrupt_rollup BEFORE UPDATE OF state ON native_child_budget
                WHEN NEW.state='{blocked_write}' BEGIN SELECT RAISE(IGNORE); END"""
            )
        delegate(ws, sid, provider)
        view = runtime(ws, sid)
        assert view["budget_used"]["tokens"] == 644
        assert view["budget_limits"]["tokens"] == 966
        assert view["continuation_state"] == "ready"
        assert view["budget_blocker"] == PAUSED
        rejected(ws, sid, "live")
        host.shutdown()
    assert len(provider.calls) == 3
    assert len(charges(tmp_path, sid)) == 1
    [(state, payload)] = journal(tmp_path, sid)
    measured = blocked_write == "charged"
    if measured:
        assert state == "measured" and json.loads(payload)["total_tokens"] == 322
    else:
        assert (state, payload) == ("running", "")
    with closing(sqlite3.connect(path(tmp_path))) as db, db:
        db.execute("DROP TRIGGER interrupt_rollup")
    with pytest.raises(BudgetExhausted):
        SessionRuntimeRegistry(repo).try_reserve_run(sid)
    for index in range(2):
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            assert native_session(ws) == sid
            view = runtime(ws, sid)
            assert view["budget_used"]["tokens"] == (966 if measured else 644)
            assert view["budget_blocker"] == PAUSED
            rejected(ws, sid, f"cold-{index}")
            host.shutdown()
        rows = charges(tmp_path, sid)
        assert len(rows) == (2 if measured else 1)
        assert journal(tmp_path, sid) == [("charged" if measured else "unknown", payload)]
        with closing(sqlite3.connect(path(tmp_path))) as db:
            assert db.execute(
                "SELECT count(*) FROM astb_budget_event WHERE chat_id=?", (sid,)
            ).fetchone()[0] == len(rows)
        with pytest.raises(BudgetExhausted):
            SessionRuntimeRegistry(repo).try_reserve_run(sid)
        assert len(provider.calls) == 3


def test_changed_child_measurement_is_left_pending_until_restored(tmp_path, provider):
    sid, repo = legacy(tmp_path, {"tokens": 966})
    assignment(provider)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        with closing(sqlite3.connect(path(tmp_path))) as db, db:
            db.execute(
                """CREATE TRIGGER interrupt_charge BEFORE INSERT ON astb_budget_charge
                WHEN NEW.run_id LIKE 'child-rollup:%' BEGIN SELECT RAISE(ABORT, 'interrupted'); END"""
            )
        delegate(ws, sid, provider)
        host.shutdown()
    [(state, encoded)] = journal(tmp_path, sid)
    assert state == "measured"
    with closing(sqlite3.connect(path(tmp_path))) as db, db:
        db.execute("DROP TRIGGER interrupt_charge")
        db.execute("UPDATE native_child_budget SET generation=2,usage_json=?",
                   (json.dumps(dict(json.loads(encoded), total_tokens=1)),))
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        rejected(ws, sid, "damaged")
        host.shutdown()
    assert len(charges(tmp_path, sid)) == 1
    assert journal(tmp_path, sid)[0][0] == "measured"
    with pytest.raises(BudgetExhausted):
        SessionRuntimeRegistry(repo).try_reserve_run(sid)
    with closing(sqlite3.connect(path(tmp_path))) as db, db:
        db.execute("UPDATE native_child_budget SET generation=1,usage_json=?", (encoded,))
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        assert runtime(ws, sid)["budget_used"]["tokens"] == 966
        host.shutdown()
    assert journal(tmp_path, sid) == [("charged", encoded)]
    assert len(provider.calls) == 3

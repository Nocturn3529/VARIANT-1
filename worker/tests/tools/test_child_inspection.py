"""Native child roster and operation history from isolated work and catalog stores."""

import json
import sqlite3
from contextlib import closing

import pytest

from tests.host.test_host import BINARY, finish, frame, native_session, provider, running, submit, worker_reply


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
PRIVATE = "fixture_private_only"


def inspect(ws, chat, child=None, *, reject=False, **extra):
    kind = "snapshot" if child is None else "detail"
    request = {"type": f"children:{kind}:get", "session_id": chat, "request_id": "read-" + kind}
    if child is not None:
        request["child_id"] = child
    request.update(extra)
    ws.send(json.dumps(request))
    reply = frame(ws, "children:rejected" if reject else "children:" + kind, request_id=request["request_id"])
    assert PRIVATE not in json.dumps(reply)
    if reject:
        assert reply["error"] and not {"activity", "children", "child"} & reply.keys()
    else:
        assert reply["session_id"] == chat and reply["revision"] >= 0
        assert reply["schema"] == ("variant1.children-snapshot.v1" if child is None else "variant1.child-detail.v1")
    return reply


def work_path(profile):
    return profile / "data/work/work.sqlite3"


def legacy_path(profile):
    return profile / "data/astb/astb.sqlite3"


def add_legacy(profile, chat):
    path = legacy_path(profile)
    with closing(sqlite3.connect(path)) as db, db:
        db.execute("""CREATE TABLE IF NOT EXISTS astb_child_handle (
            child_id TEXT PRIMARY KEY,
            child_chat_id TEXT NOT NULL DEFAULT '',
            parent_chat_id TEXT NOT NULL,
            depth INTEGER NOT NULL DEFAULT 1,
            name TEXT NOT NULL,
            task_text TEXT NOT NULL,
            context_text TEXT NOT NULL,
            action_surface TEXT NOT NULL,
            model_route_json TEXT NOT NULL DEFAULT '{}',
            project_roots_json TEXT NOT NULL DEFAULT '[]',
            status TEXT NOT NULL,
            result_text TEXT NOT NULL DEFAULT '',
            artifact_ref TEXT NOT NULL DEFAULT '',
            error TEXT NOT NULL DEFAULT '',
            usage_json TEXT NOT NULL DEFAULT '{}',
            run_generation INTEGER NOT NULL DEFAULT 1,
            usage_rollup_state TEXT NOT NULL DEFAULT 'complete',
            usage_rollup_error TEXT NOT NULL DEFAULT '',
            created_at REAL NOT NULL,
            started_at REAL,
            completed_at REAL,
            deletion_state TEXT NOT NULL DEFAULT '',
            deletion_error TEXT NOT NULL DEFAULT '',
            work_job_id TEXT NOT NULL DEFAULT '',
            updated_at REAL NOT NULL,
            terminal_reason TEXT NOT NULL DEFAULT '',
            outcome_json TEXT NOT NULL DEFAULT '{}',
            outcome_run_id TEXT NOT NULL DEFAULT ''
        )""")
        db.executescript("""
            CREATE TABLE IF NOT EXISTS astb_child_clock(id INTEGER PRIMARY KEY, revision INTEGER NOT NULL);
            INSERT OR IGNORE INTO astb_child_clock VALUES (1,0);
            CREATE TRIGGER IF NOT EXISTS astb_child_insert_clock AFTER INSERT ON astb_child_handle
            BEGIN UPDATE astb_child_clock SET revision=revision+1 WHERE id=1; END;
        """)
        for n, (target, parent) in enumerate([
            ("root", chat), ("leaf", "childchat_root"), ("elsewhere", "unrelated"),
        ], start=1):
            db.execute("""INSERT INTO astb_child_handle(child_id,child_chat_id,parent_chat_id,name,
                task_text,context_text,action_surface,status,created_at,updated_at,result_text,
                model_route_json,usage_json,outcome_json,outcome_run_id,started_at)
                VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)""", (
                "child_" + target, "childchat_" + target, parent, target, "fixture Δ", PRIVATE, "trusted-local.v1",
                "running" if target == "leaf" else "completed", n, n,
                f"[child {target}]   report Δ  \n(Self-reported by the child; verify critical results.)",
                json.dumps({"model": "legacy", "endpoint": PRIVATE, "headers": {"api_key": PRIVATE}}),
                json.dumps({"input_tokens": 9, "trace": PRIVATE}),
                json.dumps({"status": "blocked", "summary": "legacy Δ", "private": PRIVATE}),
                "leaf-run", 2,
            ))


def add_activity(profile):
    with closing(sqlite3.connect(work_path(profile))) as db, db:
        for i, owner in enumerate(["root", "leaf", "elsewhere", "leaf", "elsewhere"], start=1):
            scope = {"chat_id": "childchat_" + owner, "workspace_revision": 1, "invisible": PRIVATE}
            attr = {"run_id": "leaf-run" if i != 2 else "prev", "cell_execution_id": "cell-" + str(i)}
            db.execute("""INSERT INTO work_operation(operation_id,kind,status,scope_json,request_fingerprint,
                request_json,response_json,error,created_at,updated_at,completed_at)
                VALUES(?,?,?,?,?,?,?,?,?,?,?)""", (
                f"op-{i}", "fixture", "succeeded", json.dumps(scope), PRIVATE,
                json.dumps({"attribution": attr, "arguments": PRIVATE}),
                json.dumps({"text": PRIVATE}), PRIVATE, i, i, i,
            ))


def test_cold_reads_cannot_admit_work_or_read_as_another_owner(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        with closing(sqlite3.connect(work_path(tmp_path))) as db:
            before = db.execute("SELECT name FROM sqlite_schema ORDER BY name").fetchall()
            state = inspect(ws, chat)
            assert state["total"] == state["active"] == state["blocked"] == 0
            assert state["children"] == [] and not state["truncated"]
            inspect(ws, chat, "absent", reject=True)
            inspect(ws, chat, "", reject=True)
            inspect(ws, chat, limit=True, reject=True)
            inspect(ws, chat, chat_id="other", reject=True)
            inspect(ws, chat, scope={"chat_id": "other"}, reject=True)
            inspect(ws, "other", reject=True)
            assert db.execute("SELECT name FROM sqlite_schema ORDER BY name").fetchall() == before
        assert not host.call("GET", "/health").json()["execution"].get("active_processes")
        host.shutdown()


def test_child_failure_preserves_the_report_without_copying_it_to_job_events(tmp_path, provider):
    report = "FAILED: missing input Δ"
    provider.replies["check inputs"] = report
    parent = {"category": "operate", "code": """
child = children.spawn(task="check inputs")
assert children.wait(targets=[child], timeout_s=8)["updates"]
print(child.inspect()["status"])
"""}
    child = {"category": "operate", "code": "session.report_outcome(status='blocked',summary='Need input')"}
    provider.tool = lambda user: parent if user == "assign" else child
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        submit(ws, chat, "request", "assign")
        finish(ws, chat, "request")
        result = worker_reply(provider)
        assert result["status"] == "ok"
        [row] = inspect(ws, chat)["children"]
        detail = inspect(ws, chat, row["child_id"])["child"]
        assert detail["report"] == report
        assert detail["outcome"]["status"] == "blocked"
        assert detail["outcome"]["summary"] == "Need input"
        assert detail["outcome"]["independently_verified"] is False
        assert result["text"].strip() == row["status"] == detail["status"] == "failed"
        host.shutdown()
    assert len(provider.calls) == 4
    with closing(sqlite3.connect(work_path(tmp_path))) as db:
        job, status, attempt, error = db.execute(
            "SELECT job_id,status,attempt,error FROM work_job WHERE kind='child.execute.v1'"
        ).fetchone()
        assert (status, attempt) == ("failed", 1)
        assert error and "missing input" not in error
        events = db.execute(
            "SELECT payload_json FROM work_event WHERE aggregate_id=? AND event_type='job.failed'", (job,)
        ).fetchall()
        [(payload,)] = events
        assert json.loads(payload)["error"] == error
        assert "missing input" not in payload
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == chat
        saved = inspect(ws, chat, row["child_id"])["child"]
        assert saved["status"] == "failed" and saved["report"] == report
        assert saved["outcome"] == detail["outcome"]
        host.shutdown()
    assert len(provider.calls) == 4


def test_native_child_and_legacy_descendants_preserve_lineage_and_activity(tmp_path, provider):
    child = {"category": "operate", "code": "session.report_outcome(status='completed',summary='worker Δ')"}
    parent = {"category": "operate", "code": f"""
t = children.spawn(task='delegated fixture',name='current',context='{PRIVATE}')
assert children.wait(targets=[t],timeout_s=8)['updates']
assert t.inspect()['reported_text']=='Answer from test-A'
"""}
    provider.tool = lambda user: parent if user == "assign" else child
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        with host.ws(f"&view_role=detached_chat&view_chat_id={chat}") as observer:
            frame(observer, "hello")
            before = inspect(observer, chat)
            submit(ws, chat, "parent", "assign")
            finish(ws, chat, "parent")
            change = frame(observer, "children:changed", session_id=chat)
            assert change["schema"] == "variant1.children-changed.v1"
            assert change["revision"] > before["revision"]
            assert set(change) == {"type", "session_id", "schema", "revision"}
        result = worker_reply(provider)
        assert result["status"] == "ok", result["text"]
        first = inspect(ws, chat)
        assert first["revision"] >= change["revision"]
        current, = first["children"]
        assert current["name"] == "current" and current["status"] == "completed"
        assert current["parent_chat_id"] == chat and current["run_generation"] == 1
        assert "report" not in current and "project_roots" not in current
        assert current["outcome"]["status"] == "completed"
        detail = inspect(ws, chat, current["child_id"])
        assert detail["child"]["report"] == "Answer from test-A"
        assert detail["child"]["outcome"]["summary"] == "worker Δ"
        assert detail["child"]["outcome"]["independently_verified"] is False
        assert detail["child"]["run_id"] and detail["child"]["project_roots"]
        host.shutdown()

    add_legacy(tmp_path, chat)
    add_activity(tmp_path)
    calls = len(provider.calls)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == chat
        short = inspect(ws, chat, limit=1)
        assert short["truncated"] and len(short["children"]) == 1
        assert short["total"] == 3 and short["active"] == 1 and short["blocked"] == 2
        after = inspect(ws, chat)
        assert after["revision"] > first["revision"]
        root, leaf, restored = after["children"]
        assert restored == current
        assert root["parent_child_id"] is None and leaf["parent_child_id"] == root["child_id"]
        assert leaf["model_route"] == {"model": "legacy"} and leaf["usage"] == {"input_tokens": 9}
        assert leaf["last_activity"]["run_id"] == "leaf-run"
        assert leaf["last_activity"]["ts"] == 4
        assert root["last_activity"] is None
        page = inspect(ws, chat, "child_leaf", limit=1)
        assert page["truncated"] and page["activity_provenance"] == "canonical_work_operations"
        assert page["child"]["report"] == "  report Δ  "
        assert page["activity"][0]["scope"]["chat_id"] == "childchat_leaf"
        assert page["activity"][0]["scope"]["run_id"] == "leaf-run"
        assert page["activity"][0]["cell_execution_id"] == "cell-4"
        assert page["activity_revision"] >= 5
        with host.ws(f"&view_role=detached_chat&view_chat_id={chat}") as other:
            frame(other, "hello")
            assert inspect(other, chat, "child_leaf", limit=1) == page
            inspect(other, chat, "child_elsewhere", reject=True)
        full = inspect(ws, chat, "child_leaf", limit=1000)
        assert not full["truncated"] and [x["operation_id"] for x in full["activity"]] == ["op-4", "op-2"]
        assert full["revision"] == after["revision"] and full["activity_revision"] == page["activity_revision"]
        ws.send('{"type":"chat:session:new","request_id":"other"}')
        owner = frame(ws, "chat:session")["session"]["id"]
        assert inspect(ws, owner)["children"] == []
        for child_id in (current["child_id"], "child_leaf"):
            inspect(ws, owner, child_id, reject=True)
            inspect(ws, chat, child_id, reject=True)
        assert len(provider.calls) == calls
        host.shutdown()


def test_ambiguous_child_chat_fails_closed(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        host.shutdown()
    add_legacy(tmp_path, chat)
    with closing(sqlite3.connect(legacy_path(tmp_path))) as db, db:
        db.execute("UPDATE astb_child_handle SET child_chat_id='childchat_root' WHERE child_id='child_elsewhere'")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == chat
        inspect(ws, chat, reject=True)
        inspect(ws, chat, "child_leaf", reject=True)
        host.shutdown()

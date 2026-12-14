"""Direct Python fallback keeps agent history visible without adopting native work."""

import json
import sqlite3
import time
from contextlib import closing

import pytest

from native_child_history import operator_snapshot
from session_catalog.children import ChildSessionManager
from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit
from tests.test_rust_host_child_inspection import PRIVATE, inspect, legacy_path, work_path
from tests.test_rust_host_child_ownership import native_job
from tests.test_rust_host_profile_handoff import review
from tests.test_rust_host_release_handoff import python_chat
from work_fabric.service import WorkService


def jobs(profile):
    with closing(sqlite3.connect(work_path(profile))) as db:
        return db.execute("""SELECT job_id,status,revision,attempt,lease_epoch
            FROM work_job WHERE kind='child.execute.v1' ORDER BY job_id""").fetchall()


@pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
def test_direct_python_after_native_agent_keeps_both_histories_without_replay(tmp_path, provider):
    with python_chat(tmp_path) as (ws, session):
        sid = session["id"]
        parent = {"category": "operate", "code": "c=children.spawn(task='legacy fixture',name='prior')"}
        provider.tool = lambda user: parent if user == "first turn Ω" else None
        submit(ws, sid, "direct-1", "first turn Ω")
        run = frame(ws, "start", ticket_id="direct-1")["run_id"]
        frame(ws, "done", run_id=run, durable=True, status="ok")
        frame(ws, "run:settled", run_id=run)
        before = inspect(ws, sid)
        deadline = time.monotonic() + 8
        while before["active"] and time.monotonic() < deadline:
            time.sleep(.1)
            before = inspect(ws, sid)
        [prior] = before["children"]
        assert prior["status"] == "completed"
        prior_detail = inspect(ws, sid, prior["child_id"])
        assert prior_detail["child"]["report"]

    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        assert inspect(ws, sid, prior["child_id"])["child"]["report"] == prior_detail["child"]["report"]
        review(ws, sid, 1)
        parent = {"category": "operate", "code": f"""
c=children.spawn(task='private task',name='private name',context='{PRIVATE}')
assert children.wait(targets=[c],timeout_s=8)['updates']
assert c.inspect()['status']=='completed'
"""}
        child = {"category": "operate", "code": "session.report_outcome(status='completed',summary='private result')"}
        provider.tool = lambda user: parent if user == "delegate" else child
        submit(ws, sid, "native-1", "delegate")
        finish(ws, sid, "native-1")
        [row] = [c for c in inspect(ws, sid)["children"] if c["child_id"] != prior["child_id"]]
        detail = inspect(ws, sid, row["child_id"])
        assert row["status"] == "completed" and detail["native_receipts"]["items"]
        host.shutdown()

    provider.tool = None
    requests = len(provider.calls)
    saved = jobs(tmp_path)
    assert len(saved) == 2
    with python_chat(tmp_path) as (ws, session):
        assert session["id"] == sid and len(session["messages"]) == 4
        roster = inspect(ws, sid)
        assert roster["total"] == 2 and roster["active"] == 0
        assert roster["revision"] == before["revision"]
        assert roster["children"][0] == prior
        archived = roster["children"][1]
        for field in ("child_id", "child_chat_id", "parent_chat_id", "run_generation", "run_id", "status"):
            assert archived[field] == row[field]
        assert archived["native_history"] and archived["outcome"]["status"] == "completed"
        result = inspect(ws, sid, row["child_id"])
        assert result["child"] == {
            **archived, "report": "", "report_truncated": False, "error": "", "terminal_reason": "",
        }
        assert not result["activity"] and not result["activity_revision"]
        assert "private" not in json.dumps(result) and "Answer from test-A" not in json.dumps(result)
        assert all(job[0] not in json.dumps(result) for job in saved)
        assert inspect(ws, sid, prior["child_id"]) == prior_detail
        first = inspect(ws, sid, limit=1)
        assert first["children"] == [prior] and first["truncated"] and first["total"] == 2
        inspect(ws, "other", row["child_id"], reject=True)

    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        assert inspect(ws, sid, row["child_id"])["native_receipts"] == detail["native_receipts"]
        host.shutdown()
    assert jobs(tmp_path) == saved and len(provider.calls) == requests


CHILD = "child_" + "a" * 32
CHAT = "childchat_" + "b" * 32
RUN = "f" * 48


@pytest.fixture
def history(tmp_path):
    legacy_path(tmp_path).parent.mkdir(parents=True)
    manager = ChildSessionManager(str(legacy_path(tmp_path)), None, None)
    work = WorkService.open(data_dir=str(tmp_path / "data"))

    def read(child_id="", chat="owner"):
        return operator_snapshot(manager, work.repository, chat, child_id=child_id, limit=100)

    empty = manager.inspection_snapshot("owner")
    assert read() == empty
    job = native_job(tmp_path, "owner", work)
    assert read() == empty
    with closing(sqlite3.connect(work_path(tmp_path))) as db:
        with db:
            db.execute("""UPDATE work_job SET owner_id=?,idempotency_key=?,input_manifest_json=?,
                status='running',attempt=1,lease_owner='fixture',lease_epoch=3 WHERE job_id=?""",
                (CHILD, f"child:{CHILD}:2", json.dumps({"child_id": CHILD, "generation": 2}), job))
            db.execute("""UPDATE runtime_child SET child_id=?,child_chat_id=?,generation=2,
                assignment=?,name=?,outcome=?,status='running'""", (
                CHILD, CHAT, json.dumps({"origin": {"chat_id": "owner"}, "scope": {"chat_id": "owner"},
                                        "task": PRIVATE, "instructions": PRIVATE}),
                PRIVATE, json.dumps({"run_id": RUN, "reported_text": PRIVATE, "usage": {"private": PRIVATE},
                                     "outcome": {"status": "blocked", "summary": PRIVATE}})))
            db.execute("INSERT INTO runtime_child_run VALUES (?,?,?,?,3,'fixture')", (CHILD, 2, RUN, job))
        assert read()["total"] == 1
        yield read, manager, db


def test_operator_only_history_is_inactive_and_has_no_python_handle(history):
    read, manager, db = history
    before = db.execute("PRAGMA data_version").fetchone()
    snapshot = read()
    assert snapshot["total"] == snapshot["blocked"] == 1 and snapshot["active"] == 0
    [agent] = snapshot["children"]
    assert agent["status"] == "unconfirmed" and agent["prior_status"] == "running"
    assert agent["run_generation"] == 2 and agent["run_id"] == RUN
    assert read(CHILD)["children"][0]["native_history"] is True
    assert PRIVATE not in json.dumps([snapshot, read(CHILD)])
    assert manager.list("owner") == [] and manager.inspection_snapshot("owner")["children"] == []
    with pytest.raises(LookupError):
        manager.inspect("owner", CHILD)
    assert db.execute("PRAGMA data_version").fetchone() == before
    assert db.execute("SELECT status,lease_epoch,attempt FROM work_job").fetchone() == ("running", 3, 1)
    assert not read(CHILD, chat="other")["children"] and not read("other")["children"]


@pytest.mark.parametrize("change", [
    "UPDATE runtime_child_run SET generation=1",
    "UPDATE runtime_child_run SET job_id='another'",
    "UPDATE runtime_child_run SET run_id=lower(hex(zeroblob(24)))",
    "UPDATE runtime_child_run SET lease_epoch=4",
    "UPDATE runtime_child_run SET lease_owner='other'",
    "UPDATE work_job SET owner_id='other'",
    "UPDATE work_job SET chat_id='other'",
    "UPDATE work_job SET kind='another.kind'",
    "UPDATE work_job SET status='queued'",
    "UPDATE work_job SET input_manifest_json=json_set(input_manifest_json,'$.generation',1)",
    "UPDATE work_job SET input_manifest_json=json_set(input_manifest_json,'$.child_id','other')",
    "UPDATE work_job SET scope_json=json_set(scope_json,'$.chat_id','other')",
    "UPDATE runtime_child SET assignment=json_set(assignment,'$.origin.chat_id','other')",
    "UPDATE runtime_child SET assignment=json_set(assignment,'$.scope.chat_id','other')",
    "UPDATE runtime_child SET outcome='missing'",
    "UPDATE runtime_child SET parent_chat_id='other'",
    "UPDATE runtime_child SET child_chat_id='childchat_private'",
    "UPDATE runtime_child SET updated_at='private'",
    "INSERT INTO work_retired_chat(chat_id,retired_at) VALUES ('owner',1)",
    "INSERT INTO runtime_child_tombstone(parent_chat_id,started_at) VALUES ('owner',1)",
    "DROP TABLE runtime_child_run",
])
def test_unmatched_or_retired_identity_stays_out_of_snapshot_and_detail(history, change):
    read, manager, db = history
    with db:
        db.execute(change)
    for target in ("", CHILD):
        assert read(target) == manager.inspection_snapshot("owner", child_id=target)


@pytest.mark.parametrize("key,chat", [(CHILD, "another"), ("other", CHAT), ("other", "another")])
def test_archived_identity_cannot_override_an_existing_handle(history, key, chat):
    read, manager, work = history
    job = work.execute("SELECT job_id FROM work_job").fetchone()[0] if (key, chat) == ("other", "another") else ""
    with closing(sqlite3.connect(manager.path)) as db, db:
        db.execute("""INSERT INTO astb_child_handle(child_id,child_chat_id,parent_chat_id,name,task_text,
            context_text,action_surface,status,created_at,updated_at,work_job_id)
            VALUES(?,?,'another','prior','prior','','fixture','completed',1,1,?)""", (key, chat, job))
    assert not read()["children"] and not read(CHILD)["children"]
    assert read(key, "another")["children"][0]["name"] == "prior"

"""A native child can have restricted tool receipts even with no legacy Work activity."""

import hashlib
import json
import sqlite3
from contextlib import closing

import pytest

from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit
from tests.test_rust_host_child_inspection import PRIVATE, add_legacy, inspect, work_path


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


def receipt_path(root):
    return root / "data/astb/kernel-tool-receipts.sqlite3"


def assign(ws, provider, *, restart=False):
    chat = native_session(ws)
    code = """
child = children.spawn(task="fixture", name="current")
assert children.wait(targets=[child], timeout_s=10)["updates"]
assert child.inspect()["status"] == "completed"
"""
    if restart:
        code += """
child = child.restart()
assert children.wait(targets=[child], timeout_s=10)["updates"]
assert child.inspect()["status"] == "completed"
"""
    worker = "session.report_outcome(status='completed',summary='agent summary')"
    provider.tool = lambda user: {"category": "operate", "code": code if user == "assign" else worker}
    submit(ws, chat, "root", "assign")
    finish(ws, chat, "root")
    roster = inspect(ws, chat)
    assert "native_receipts" not in roster
    [row] = roster["children"]
    assert row["status"] == "completed" and row["run_generation"] == (2 if restart else 1)
    return chat, row


def test_only_current_native_run_receipts_survive_reopen_and_detached_inspection(tmp_path, provider):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            chat, row = assign(ws, provider, restart=True)
            detail = inspect(ws, chat, row["child_id"])
            assert detail["activity"] == [] and detail["activity_provenance"] == "canonical_work_operations"
            with closing(sqlite3.connect(receipt_path(tmp_path))) as db:
                records = db.execute(
                    "SELECT run_id,id FROM kernel_tool_admission WHERE chat_id=?",
                    (row["child_chat_id"],),
                ).fetchall()
                assert len(records) == 2 and len(dict(records)) == 2
                receipt = dict(records)[row["run_id"]]
            expected = {
                "schema": "variant1.child-receipts.v1", "parent_chat_id": chat,
                "child_id": row["child_id"], "child_chat_id": row["child_chat_id"],
                "run_id": row["run_id"], "run_generation": 2, "truncated": False,
                "items": [{"receipt_id": receipt, "kind": "session", "status": "ok"}],
            }
            assert detail["native_receipts"] == expected
            ws.send('{"type":"chat:session:new","request_id":"other"}')
            other = frame(ws, "chat:session")["session"]["id"]
            inspect(ws, other, row["child_id"], reject=True)
        host.shutdown()
    calls = len(provider.calls)
    add_legacy(tmp_path, chat)
    with running(tmp_path, mode="native") as host:
        with host.ws(f"&view_role=detached_chat&view_chat_id={chat}") as ws:
            frame(ws, "hello")
            assert inspect(ws, chat, row["child_id"])["native_receipts"] == expected
            assert "native_receipts" not in inspect(ws, chat, "child_leaf")
        host.shutdown()
    assert len(provider.calls) == calls


def encode_origin(origin):
    encoded = json.dumps(origin, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
    return hashlib.sha256(encoded.encode()).hexdigest(), encoded


def insert_examples(db, row):
    chat, run = row["child_chat_id"], row["run_id"]
    generation, raw = db.execute(
        "SELECT generation,origin FROM kernel_tool_admission WHERE chat_id=? AND run_id=?", (chat, run)
    ).fetchone()
    latest = []
    for index, (kind, status) in enumerate([(PRIVATE, "failed"), ("read_file", "unknown_effect"), ("grep", None)]):
        origin = dict(json.loads(raw), nested_call_id=f"fixture-{index}")
        key, encoded = encode_origin(origin)
        db.execute(
            "INSERT INTO kernel_tool_admission VALUES(?,?,?,?,?,?,?,?)",
            (key, chat, run, generation, encoded, kind, PRIVATE, 5_000_000_000 + index),
        )
        if status:
            db.execute(
                "INSERT INTO kernel_tool_outcome VALUES(?,?,?,?,?,?)",
                (key, status, PRIVATE, PRIVATE, json.dumps({"value": PRIVATE}), 5_000_000_100 + index),
            )
        latest.insert(0, {"receipt_id": key, "kind": kind if kind != PRIVATE else "other", "status": status or "pending"})
    return latest


def test_metadata_is_bounded_read_only_and_requires_the_exact_parent_job_and_origin(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat, row = assign(ws, provider)
        child = row["child_id"]
        with closing(sqlite3.connect(receipt_path(tmp_path))) as db, closing(sqlite3.connect(work_path(tmp_path))) as work:
            with db:
                latest = insert_examples(db, row)
            version = db.execute("PRAGMA data_version").fetchone()
            page = inspect(ws, chat, child, limit=2)["native_receipts"]
            assert page["truncated"] and page["items"] == latest[:2]
            full = inspect(ws, chat, child)["native_receipts"]
            assert not full["truncated"] and full["items"][:3] == latest
            assert db.execute("PRAGMA data_version").fetchone() == version
            with db:
                db.execute("UPDATE kernel_worker_profile SET parent_chat_id='other' WHERE chat_id=?", (row["child_chat_id"],))
            assert "native_receipts" not in inspect(ws, chat, child)
            with db:
                db.execute("UPDATE kernel_worker_profile SET parent_chat_id=? WHERE chat_id=?", (chat, row["child_chat_id"]))
            with work:
                work.execute("UPDATE runtime_child_run SET lease_epoch=lease_epoch+1 WHERE child_id=?", (child,))
            assert "native_receipts" not in inspect(ws, chat, child)
            with work:
                work.execute("UPDATE runtime_child_run SET lease_epoch=lease_epoch-1 WHERE child_id=?", (child,))
            assert inspect(ws, chat, child)["native_receipts"] == full
            pending = latest[0]["receipt_id"]
            raw, = db.execute("SELECT origin FROM kernel_tool_admission WHERE id=?", (pending,)).fetchone()
            origin = json.loads(raw)
            generation = origin["kernel_generation"]
            for invalid in (int(generation), "0" + generation, "+" + generation, str(int(generation) + 1)):
                changed, encoded = encode_origin(dict(origin, kernel_generation=invalid))
                with db:
                    db.execute("UPDATE kernel_tool_admission SET id=?,origin=? WHERE id=?", (changed, encoded, pending))
                assert "native_receipts" not in inspect(ws, chat, child)
                pending = changed
            with db:
                db.execute("UPDATE kernel_tool_admission SET id=?,origin=? WHERE id=?", (latest[0]["receipt_id"], raw, pending))
            assert inspect(ws, chat, child)["native_receipts"] == full
            with db:
                db.execute("UPDATE kernel_tool_admission SET origin='{}' WHERE id=?", (latest[0]["receipt_id"],))
            assert "native_receipts" not in inspect(ws, chat, child)

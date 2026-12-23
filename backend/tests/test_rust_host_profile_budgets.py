"""Review stopped chat budgets on disposable copies without any model requests."""

from contextlib import closing
import sqlite3

import pytest

from session_runtime import RuntimeIdentity
from tests.test_rust_host import BINARY
from tests.test_rust_host_profile_check import check
from tests.test_rust_host_profile_copy import transfer
from tests.test_rust_host_session_budget import PAUSED, legacy, path


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


def test_upgrade_reports_budget_reasons_without_disclosing_or_changing_rows(tmp_path):
    root = tmp_path.resolve() / "source"
    root.mkdir()
    _, repo = legacy(root, {})
    kinds = ("reached", "paused", "active", "invalid", "pending", "unlimited", "retired")
    for chat in kinds:
        repo.ensure_runtime(chat, RuntimeIdentity())
        state = PAUSED if chat in ("paused", "reached", "retired") else "ready"
        limits = {} if chat == "unlimited" else {"tokens": 7}
        repo.update_continuation(chat, state, limits=limits)
    with closing(sqlite3.connect(path(root))) as db, db:
        db.execute("UPDATE astb_chat_runtime SET budget_used_json=? WHERE chat_id='reached'", ('{"tokens":7}',))
        db.execute("UPDATE astb_chat_runtime SET budget_limits_json=? WHERE chat_id='invalid'",
                   ('{"private-sentinel":43}',))
        db.execute("UPDATE astb_chat_runtime SET tombstoned_at=10 WHERE chat_id='retired'")
        for chat in ("pending", "unlimited", "reached"):
            db.execute("""INSERT INTO native_child_budget
                (child_id,child_chat_id,parent_chat_id,generation,job_id,run_id,
                 state,usage_json,binding_sha256,updated_at)
                VALUES(?,?,?,1,?,?,'running','',?,10)""", (chat, "child-" + chat, chat, chat, chat, "0" * 64))
    fields = {"session_limits_reached", "session_budgets_paused",
              "session_budgets_invalid", "session_budgets_pending"}
    assert fields.isdisjoint(check(root)["warnings"])
    report = check(root, upgrade=True)
    assert fields <= set(report["warnings"])
    counts = report["stores"]["astb"]
    assert {field: counts[field] for field in fields} == dict.fromkeys(fields, 1)
    assert counts["unconfirmed_child_usage"] == 3
    copy = root.parent / "trial"
    transfer(root, copy)
    assert check(root, upgrade=True, copy=copy)["stores"]["astb"] == counts
    assert check(copy, upgrade=True)["stores"]["astb"] == counts

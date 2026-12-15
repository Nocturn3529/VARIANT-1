"""Check saved session controls without starting a worker or a service."""

import json
from contextlib import closing
import sqlite3

import pytest

from session_runtime import SessionRuntimeRepository
from tests.test_rust_host import BINARY
from tests.test_rust_host_profile_check import check, database
from tests.test_rust_host_profile_copy import transfer

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def controls(root, state):
    db = database(root)
    SessionRuntimeRepository(str(db))
    with closing(sqlite3.connect(db)) as conn, conn:
        conn.execute(
            "CREATE TABLE session_control(singleton INTEGER PRIMARY KEY, state_json TEXT, "
            "revision INTEGER, updated_at REAL)"
        )
        conn.execute("INSERT INTO session_control VALUES(1,?,1,20.5)", (json.dumps(state),))
    return db


@pytest.mark.parametrize("state", [None, {}, {"freeze_mutation": True},
                                   {"stop_new_kernels": False, "private-sentinel": "value"}])
def test_optional_or_valid_controls_can_be_rehearsed_without_writes(tmp_path, state):
    root = tmp_path / "original"
    if state is None:
        SessionRuntimeRepository(str(database(root)))
    else:
        controls(root, state)
    assert "astb" in check(root)["stores"]
    assert "astb" in check(root, upgrade=True)["verified_upgrades"]


@pytest.mark.parametrize("sql", [
    "DELETE FROM session_control",
    "UPDATE session_control SET singleton=2",
    "UPDATE session_control SET revision=0",
    "UPDATE session_control SET updated_at=1e999",
    "UPDATE session_control SET state_json='[]'",
    "UPDATE session_control SET state_json='private-sentinel'",
    """UPDATE session_control SET state_json='{"stop_new_kernels":null}'""",
    """UPDATE session_control SET state_json='{"freeze_mutation":1}'""",
    "ALTER TABLE session_control RENAME COLUMN revision TO invalid",
])
def test_unreadable_control_record_blocks_inspection_and_copy(tmp_path, sql):
    root = tmp_path / "original"
    db = controls(root, {"stop_new_kernels": True})
    with closing(sqlite3.connect(db)) as conn, conn:
        conn.execute(sql)
    for upgrade in (False, True):
        assert check(root, upgrade=upgrade, blocked=True)["reason"] == "check_session_store"
    destination = tmp_path / "trial"
    assert transfer(root, destination, blocked=True)["reason"] == "check_session_store"
    assert not destination.exists()

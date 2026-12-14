"""Validate a Python execution store through two native starts and a rollback."""

from contextlib import closing
import sqlite3

import pytest

from artifacts import ContentAddressedArtifactStore
from execution_hosts import ExecutionRepository
from execution_hosts.models import ExecutionOwner, ProcessRecipe
from tests.test_rust_host import BINARY, execution, frame, native_session, running


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def test_native_boot_preserves_historical_python_health_options(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        ws.send('{"type":"chat:session:new","request_id":"next"}')
        other = frame(ws, "chat:session")["navigation"]["effective_id"]
    db_path = tmp_path / "data/execution/execution.sqlite3"
    store = ContentAddressedArtifactStore(str(tmp_path / "fixture-artifacts"))
    legacy = ExecutionRepository(path=str(db_path), artifact_store=store)
    health = {
        "discarded": {"kind": "process", "port": 1},
        "invalid": {"kind": "tcp", "port": 0},
        "history": {"kind": "process", "statuses": [200]},
        "ordinary": {},
        "sibling": {},
    }
    for key, check in health.items():
        owner = other if key == "sibling" else chat
        legacy.reserve_process(
            process_id=key, owner=ExecutionOwner("chat", owner, {"chat_id": owner}),
            recipe=ProcessRecipe(("fixture-never-executed",), str(tmp_path), health_check=check),
            backend_instance_id="previous-python",
        )
        if key in {"history", "ordinary", "sibling"}:
            legacy.transition_process(key, "exited", exit_code=0)
    with closing(sqlite3.connect(db_path)) as db:
        original = dict(db.execute("SELECT process_id,recipe_json FROM execution_process"))
    for restart in range(2):
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            assert native_session(ws) == other
            snapshot = execution(ws, chat, "execution:get", outcome="snapshot")
            rows = {row["id"]: row for row in snapshot["processes"]}
            assert set(rows) == set(health) - {"sibling"}
            for key in ("discarded", "invalid"):
                assert rows[key]["state"] == "unknown_effect"
                assert rows[key]["pid"] is None
                assert rows[key]["recovery"]["automatic_restart_suppressed"] is True
                assert rows[key]["recovery"]["controllable"] is False
            assert rows["invalid"]["recipe"] is None
            assert rows["invalid"]["recipe_status"] == "unsupported_health_check"
            assert rows["discarded"]["recipe"]["health_check"] == health["discarded"]
            assert rows["history"]["recipe"]["health_check"] == health["history"]
            assert rows["ordinary"]["state"] == "exited"
            assert sorted(snapshot["recovery"]["processes"]) == ([] if restart else ["discarded", "invalid"])
            sibling = execution(ws, other, "execution:get", outcome="snapshot")
            assert [row["id"] for row in sibling["processes"]] == ["sibling"]
            execution(ws, chat, "process:get", process_id="invalid", outcome="rejected")
    with closing(sqlite3.connect(db_path)) as db:
        assert dict(db.execute("SELECT process_id,recipe_json FROM execution_process")) == original
    restored = ExecutionRepository(path=str(db_path), artifact_store=store)
    for key, check in health.items():
        assert restored.get_process(key).recipe.health_check == check

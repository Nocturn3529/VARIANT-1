"""Keep host-only environment overrides out of process records across host changes."""

from contextlib import closing
import json
import sqlite3
import sys

import pytest

from artifacts import ContentAddressedArtifactStore
from execution_hosts import ExecutionRepository
from execution_hosts.models import ExecutionOwner, ProcessRecipe
from tests.test_rust_host import BINARY, execution, native_session, running


VISIBLE = {"FIXTURE": "visible", "VARIANT1_RUSTIC": "ordinary"}
HIDDEN = {
    "VARIANT1_RUST_SYNTHETIC": "synthetic-selector",
    "  Variant1_Rust_Example  ": "synthetic-spaced-selector",
    "Variant1_SecretStore_Key": "synthetic-key-path",
}
COMMAND = """
import os
assert os.environ["FIXTURE"] == "visible" and os.environ["VARIANT1_RUSTIC"] == "ordinary"
assert not any(k.upper().startswith("VARIANT1_RUST_") for k in os.environ)
assert not any(k.upper() == "VARIANT1_SECRETSTORE_KEY" for k in os.environ)
"""
native = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def stored(path, process):
    with closing(sqlite3.connect(path)) as db:
        return db.execute("SELECT recipe_json FROM execution_process WHERE process_id=?",
                          (process,)).fetchone()[0]


def seed(tmp_path, owner):
    path = tmp_path / "data/execution/execution.sqlite3"
    store = ContentAddressedArtifactStore(str(tmp_path / "fixture-artifacts"))
    legacy = ExecutionRepository(path=str(path), artifact_store=store)
    legacy.reserve_process(
        process_id="older", owner=ExecutionOwner("chat", owner, {"chat_id": owner}),
        recipe=ProcessRecipe(("never-launched",), str(tmp_path), environment=VISIBLE),
        backend_instance_id="previous-python",
    )
    legacy.transition_process("older", "exited", exit_code=0)
    recipe = json.loads(stored(path, "older"))
    recipe["environment"].update(HIDDEN)
    raw = json.dumps(recipe)
    with closing(sqlite3.connect(path)) as db, db:
        db.execute("UPDATE execution_process SET recipe_json=? WHERE process_id='older'", (raw,))
    return legacy, path, raw


def test_python_recipe_filters_after_name_normalization_and_keeps_history(tmp_path):
    legacy, path, original = seed(tmp_path, "old")
    assert legacy.get_process("older").recipe.environment == VISIBLE
    assert stored(path, "older") == original
    recipe = ProcessRecipe(("never-launched",), str(tmp_path), environment={**VISIBLE, **HIDDEN})
    assert recipe.to_dict()["environment"] == VISIBLE


@native
def test_native_process_stores_only_effective_overrides(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        row = execution(ws, chat, "process:start", command=[sys.executable, "-I", "-B", "-c", COMMAND],
                        cwd=str(tmp_path), environment={**VISIBLE, **HIDDEN})
        done = execution(ws, chat, "process:wait", process_id=row["id"], timeout=10)
        assert done["exit_code"] == 0
        assert row["recipe"]["environment"] == done["recipe"]["environment"] == VISIBLE
    raw = stored(tmp_path / "data/execution/execution.sqlite3", row["id"])
    assert json.loads(raw)["environment"] == VISIBLE


@native
def test_old_overrides_are_hidden_without_rewriting_earlier_recipes(tmp_path):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
    legacy, path, original = seed(tmp_path, chat)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == chat
        row = execution(ws, chat, "process:get", process_id="older")
        snapshot = execution(ws, chat, "execution:get", outcome="snapshot")
        assert row["recipe"]["environment"] == VISIBLE
        assert snapshot["processes"][0]["recipe"]["environment"] == VISIBLE
        assert row["state"] == "exited" and row["pid"] is None
    assert stored(path, "older") == original
    assert legacy.get_process("older").recipe.environment == VISIBLE

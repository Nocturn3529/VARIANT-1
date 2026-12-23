"""Keep host-only environment overrides out of process records across host changes."""

from contextlib import closing
import json
import sqlite3
import sys

import pytest

from tests.host.test_host import BINARY, execution, native_session, running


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

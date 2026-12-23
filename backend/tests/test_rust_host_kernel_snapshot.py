"""Check that chat display and refresh leave a new interpreter ledger untouched."""

from contextlib import closing
import json
import sqlite3

import pytest

from tests.test_rust_host import BINARY, frame, inventory, native_session, provider, running
from tests.test_rust_host_continuity import command, execute


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def ledger_state(db):
    return (
        db.execute("PRAGMA data_version").fetchone()[0],
        db.execute("SELECT name FROM sqlite_master WHERE name LIKE 'kernel_capsule_%' ORDER BY name").fetchall(),
    )


@pytest.mark.parametrize("mode", ["native", "native-trial"])
@pytest.mark.parametrize("request_type", ["chat:session:get", "chat:runtime:get"])
def test_showing_chat_does_not_initialize_capsules(tmp_path, mode, request_type):
    with running(tmp_path, mode=mode) as host, host.ws() as ws:
        frame(ws, "hello", service_runtime="native")
        ledger = tmp_path / "data" / "astb" / "kernel-cells.sqlite3"
        with closing(sqlite3.connect(ledger.as_uri() + "?mode=ro", uri=True)) as db:
            before = ledger_state(db)
            assert ("kernel_capsule_authority",) not in before[1]
            ws.send('{"type":"chat:sessions"}')
            sid = frame(ws, "chat:sessions")["active_id"]
            for index in range(2):
                key = f"read-{index}"
                ws.send(json.dumps({"type": request_type, "id": sid, "request_id": key}))
                if request_type == "chat:session:get":
                    session = frame(ws, "chat:session")["session"]
                    assert session["id"] == sid
                    runtime = session["runtime"]
                else:
                    runtime = frame(ws, "chat:runtime", request_id=key, session_id=sid)["runtime"]
                state = runtime["kernel"]
                assert state["state"] == "absent" and state["generation"] == 0
                assert state["pid"] is None and state["runtime_profile"]
                assert ledger_state(db) == before
            assert not inventory(ws)
            assert ledger_state(db) == before
            if mode == "native":
                result = command(ws, sid, "continuity.get")
                assert result["runtime_chat_id"] == sid
                assert result["policy"]["override"] is None
        host.shutdown()


def test_session_refresh_keeps_the_live_worker_and_separates_saved_state(tmp_path, provider):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        assert execute(ws, provider, sid, "baseline", "total = 41; print(total)") == "41"
        first, = inventory(ws)
        saved = command(ws, sid, "checkpoint", generation=first["generation"], reason="manual test")
        assert saved["status"] == "captured"
        ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
        snapshot = frame(ws, "chat:session")["session"]
        assert snapshot["id"] == sid
        live = snapshot["runtime"]["kernel"]
        assert live["state"] == "ready"
        assert (live["pid"], live["generation"]) == (first["pid"], first["generation"])
        assert not {"latest_checkpoint", "latest_auto_restore", "latest_recoverable_checkpoint",
                    "latest_capsule", "legacy_recovery"}.intersection(live)
        explicit = command(ws, sid, "continuity.get")
        assert explicit["latest_checkpoint"]["capsule_ref"] == saved["capsule_ref"]
        assert execute(ws, provider, sid, "continue", "print(total + 1)") == "42"
        host.shutdown()

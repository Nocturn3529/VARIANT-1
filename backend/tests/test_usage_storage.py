"""Usage history is optional and must survive an interrupted handoff between hosts."""

from contextlib import closing
from datetime import datetime, timezone
import json
import os
import sqlite3

import pytest

from model_runtime.usage_ledger import ModelUsageLedger
from observability.cloud_usage import CloudUsageTelemetry
from tests.test_rust_host import BINARY, finish, native_session, provider, running, submit
from tests.test_rust_host_usage import HIDDEN, cloud_path, ledger_path, query, wire


def alias(path, target, kind):
    try:
        if kind == "symlink":
            path.symlink_to(target, target_is_directory=target.is_dir())
        else:
            os.link(target, path)
    except PermissionError as exc:
        pytest.skip(f"Cannot create a disposable link on this volume: {exc}")


@pytest.mark.parametrize("kind", ["hardlink", "symlink"])
@pytest.mark.parametrize("suffix", ["", "-wal", "-shm", "-journal"])
def test_ledger_checks_main_and_sidecars_on_each_open(tmp_path, kind, suffix):
    path = ledger_path(tmp_path)
    ledger = ModelUsageLedger(path)
    if not suffix:
        path.unlink()
    marker = tmp_path / "outside"
    marker.touch()
    entry = path.with_name(path.name + suffix)
    alias(entry, marker, kind)
    baseline = path.read_bytes()
    with pytest.raises(ValueError, match="storage file"):
        ModelUsageLedger(path)
    with pytest.raises(ValueError, match="storage file"):
        ledger.read()
    assert entry.samefile(marker) and marker.read_bytes() == b""
    assert path.read_bytes() == baseline


def test_linked_parent_is_refused_before_creation(tmp_path):
    outside = tmp_path / "outside"
    outside.mkdir()
    root = tmp_path / "alias"
    alias(root, outside, "symlink")
    usage = CloudUsageTelemetry(str(cloud_path(root)))
    usage.record("gemini", "example", 1, 2, 3)
    assert usage.snapshot()["total"]["calls"] == 1
    with pytest.raises(ValueError, match="storage directory"):
        ModelUsageLedger(ledger_path(root))
    assert not list(outside.iterdir())


@pytest.mark.parametrize("statement", [
    "CREATE TABLE unrelated(id INTEGER)",
    "CREATE VIEW unrelated AS SELECT 1",
    "PRAGMA user_version=12",
])
def test_usage_never_initializes_an_unrecognized_ledger(tmp_path, statement):
    path = tmp_path / "existing.sqlite3"
    with closing(sqlite3.connect(path)) as db:
        db.execute(statement)
    before = path.read_bytes()
    with pytest.raises(ValueError, match="usage ledger"):
        ModelUsageLedger(path)
    assert path.read_bytes() == before


def change(usage, model="example"):
    usage.record("gemini", model, 1, 2, 3)
    return usage.snapshot()["total"]["calls"]


@pytest.mark.parametrize("kind", ["hardlink", "symlink"])
def test_aggregate_does_not_use_a_predictable_scratch_path(tmp_path, kind):
    path = cloud_path(tmp_path)
    path.parent.mkdir()
    marker = tmp_path / "outside"
    marker.write_bytes(b"keep")
    previous_scratch = path.with_suffix(".json.tmp")
    alias(previous_scratch, marker, kind)
    assert change(CloudUsageTelemetry(str(path))) == 1
    assert marker.read_bytes() == b"keep" and previous_scratch.samefile(marker)
    assert change(CloudUsageTelemetry(str(path))) == 2


@pytest.mark.parametrize("kind", ["hardlink", "symlink"])
@pytest.mark.parametrize("stage", ["load", "update"])
def test_aggregate_rechecks_ownership_and_ignores_aliases(tmp_path, kind, stage):
    path = cloud_path(tmp_path)
    assert change(CloudUsageTelemetry(str(path))) == 1
    marker = tmp_path / "outside"
    original = path.read_bytes()
    if stage == "update":
        usage = CloudUsageTelemetry(str(path))
    path.rename(marker)
    alias(path, marker, kind)
    if stage == "load":
        usage = CloudUsageTelemetry(str(path))
    assert change(usage) == (1 if stage == "load" else 2)
    assert path.samefile(marker) and marker.read_bytes() == original


@pytest.mark.parametrize("original", [
    b"broken", b'{"days":[]}', b'{"version":4,"days":{}}', b'{"days":{},"days":{}}',
    b'{"days":{},"limits":null}', b'{"days":{},"future":NaN}',
])
def test_unsupported_aggregates_stay_untouched(tmp_path, original):
    path = cloud_path(tmp_path)
    path.parent.mkdir()
    path.write_bytes(original)
    assert change(CloudUsageTelemetry(str(path))) == 1
    assert path.read_bytes() == original


@pytest.mark.parametrize("day", [
    None, {"providers": []}, {"providers": {"gemini": {"models": [], "calls": 1}}},
    {"providers": {"gemini": {"calls": "invalid", "models": {}}}},
    {"providers": {}, "hours": {"12": {"requests": []}}},
])
def test_invalid_buckets_cannot_break_request_accounting(tmp_path, day):
    path = tmp_path / "usage.json"
    stamp = datetime(2026, 7, 17, 12, tzinfo=timezone.utc).timestamp()
    data = json.dumps({"days": {"2026-07-17": day}}).encode()
    path.write_bytes(data)
    assert change(CloudUsageTelemetry(str(path), wall_clock=lambda: stamp)) == 1
    assert path.read_bytes() == data


def test_unrecognized_calendar_keys_are_preserved_across_writes(tmp_path):
    path = tmp_path / "usage.json"
    path.write_bytes(b'{"days":{"future-key":{},"2025-01-01":{}}}')
    stamp = datetime(2026, 7, 17, 12, tzinfo=timezone.utc).timestamp()
    assert change(CloudUsageTelemetry(str(path), wall_clock=lambda: stamp)) == 1
    days = json.loads(path.read_bytes())["days"]
    assert set(days) == {"future-key", "2026-07-17"} and days["future-key"] == {}


@pytest.mark.parametrize("action", ["created", "changed", "deleted"])
def test_stale_aggregate_never_replaces_another_writers_totals(tmp_path, action):
    path = cloud_path(tmp_path)
    if action != "created":
        change(CloudUsageTelemetry(str(path)), "before")
    stale = CloudUsageTelemetry(str(path))
    if action == "deleted":
        path.unlink()
    else:
        change(CloudUsageTelemetry(str(path)), "newer")
        before = path.read_bytes()
    for _ in range(2):
        change(stale, "older")
    if action == "deleted":
        assert not path.exists()
    else:
        assert path.read_bytes() == before


def test_repeated_saves_preserve_other_aggregate_fields(tmp_path):
    path = cloud_path(tmp_path)
    usage = CloudUsageTelemetry(str(path))
    assert not path.parent.exists()
    assert change(usage) == 1
    stored = json.loads(path.read_bytes())
    path.write_text(json.dumps({**stored, "extra": 7}), encoding="utf-8")
    usage = CloudUsageTelemetry(str(path))
    assert change(usage) == 2 and change(usage) == 3
    assert json.loads(path.read_bytes())["extra"] == 7
    assert CloudUsageTelemetry(str(path)).snapshot()["total"]["calls"] == 3


@pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")
@pytest.mark.parametrize("kind", ["hardlink", "symlink"])
@pytest.mark.parametrize("suffix", ["", "-wal", "-shm", "-journal"])
def test_linked_usage_storage_does_not_block_an_explicit_chat(tmp_path, provider, kind, suffix):
    db = ledger_path(tmp_path)
    aggregate = cloud_path(tmp_path)
    db.parent.mkdir(exist_ok=True, parents=True)
    if suffix:
        ModelUsageLedger(db)
    marker = tmp_path / "outside"
    marker.touch()
    alias(db.with_name(db.name + suffix), marker, kind)
    totals = tmp_path / "prior.json"
    totals.write_bytes(b'{"version":3,"days":{},"limits":{}}')
    alias(aggregate, totals, kind)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            submit(ws, sid, "one", "hello")
            assert finish(ws, sid, "one") == "Answer from test-A"
            assert query(ws)["usage_ledger_available"] is False
        host.shutdown()
    assert marker.read_bytes() == b""
    assert aggregate.samefile(totals) and totals.read_bytes() == b'{"version":3,"days":{},"limits":{}}'
    assert len(provider.calls) == 1


@pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")
def test_newer_native_totals_survive_an_old_writer_and_an_explicit_python_reopen(tmp_path, wire):
    path = cloud_path(tmp_path)
    stale = CloudUsageTelemetry(str(path))
    assert change(stale) == 1
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "one", "hello")
        assert finish(ws, sid, "one") == HIDDEN
        assert query(ws, "model:usage", days=7)["model_usage"]["totals"]["requests"] == 2
        host.shutdown()
    native = path.read_bytes()
    change(stale, "stale")
    assert native == path.read_bytes()
    reopened = CloudUsageTelemetry(str(path))
    assert change(reopened, "reopened") == 3
    assert len(ModelUsageLedger(ledger_path(tmp_path)).read()["items"]) == 1
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        assert query(ws, "model:usage", days=7)["model_usage"]["totals"]["requests"] == 3
        assert not query(ws)["items"]
        host.shutdown()
    assert len(wire.sizes) == 1

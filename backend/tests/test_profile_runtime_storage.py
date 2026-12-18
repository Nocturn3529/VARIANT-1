"""Only the selected private runtime files can be reopened by the previous host."""

from contextlib import closing
import gc
import subprocess

import pytest

from agent_engine.sqlite_snapshot_store import SQLiteRunSnapshotStore
from artifacts.store import ContentAddressedArtifactStore
from desktop_fabric.repository import DesktopFabricRepository
from host_profile_owner import _check_databases
from kernel_runtime.cell_ledger import KernelCellLedgerStore
from messaging_gateway.store import MessagingIngressStore
from tests.test_context_storage import alias
from tests.test_rust_host_profile_owner import command


STORES = [
    ("data/agent/snapshots.sqlite3", SQLiteRunSnapshotStore),
    ("config/messaging.sqlite3", MessagingIngressStore),
    ("data/desktop/desktop-fabric.sqlite3", DesktopFabricRepository),
    ("data/astb/kernel-cells.sqlite3", KernelCellLedgerStore),
    ("data/astb/artifacts/artifact-grants.sqlite3", ContentAddressedArtifactStore),
]


def open_store(factory, path):
    return factory(str(path.parent if factory is ContentAddressedArtifactStore else path))


@pytest.mark.parametrize("location,factory", STORES)
@pytest.mark.parametrize("suffix", ["", "-wal", "-shm", "-journal"])
@pytest.mark.parametrize("kind", ["hardlink", "symlink"])
def test_profile_and_reopened_runtime_reject_alias(tmp_path, location, factory, suffix, kind):
    root = tmp_path / "old profile"
    path = root / location
    store = open_store(factory, path)
    gc.collect()
    entry = path.with_name(path.name + suffix)
    if not suffix:
        entry.unlink()
    marker = alias(tmp_path, entry, kind)
    before = path.read_bytes()
    with pytest.raises(ValueError, match="storage file"):
        _check_databases(root / "data")
    with pytest.raises(ValueError, match="storage file"):
        open_store(factory, path)
    with pytest.raises(ValueError, match="storage file"):
        connection = store._grant_connection() if factory is ContentAddressedArtifactStore else closing(store._connect())
        with connection:
            pytest.fail("opened a shared database")
    assert entry.samefile(marker) and not marker.read_bytes() and path.read_bytes() == before


@pytest.mark.parametrize("location,factory", STORES)
def test_linked_parent_is_rejected_before_creating_files(tmp_path, location, factory):
    target = tmp_path / "unrelated"
    target.mkdir()
    root = tmp_path / "profile"
    try:
        root.symlink_to(target, target_is_directory=True)
    except OSError as exc:
        pytest.skip(f"symlink unavailable: {exc}")
    with pytest.raises(ValueError, match="storage directory"):
        open_store(factory, root / location)
    assert not list(target.iterdir())


@pytest.mark.parametrize("location", [location for location, _ in STORES])
def test_direct_downgrade_stops_before_any_store_opens(tmp_path, location):
    root = tmp_path / "trial Ω"
    path = root / location
    path.parent.mkdir(parents=True)
    marker = alias(tmp_path, path, "hardlink")
    record = root / "python.json"
    args, env = command(root, "python", record)
    result = subprocess.run(args, env=env, cwd=root, timeout=10, capture_output=True)
    assert result.returncode and b"profile database" in result.stderr
    assert b"private-sentinel" not in result.stdout + result.stderr
    assert not record.exists() and not (root / "config/tools.json").exists()
    assert path.samefile(marker) and not marker.read_bytes()
    assert set(root.rglob("*.sqlite3")) == {path}


@pytest.mark.parametrize("name,value", [
    ("VARIANT1_AGENT_SNAPSHOT_DB", "snapshots.sqlite3"),
    ("VARIANT1_AGENT_SNAPSHOT_DIR", "."),
    ("VARIANT1_MESSAGING_CONFIG", "snapshots.json"),
    ("VARIANT1_DESKTOP_FABRIC_DB", "snapshots.sqlite3"),
])
def test_legacy_override_checks_the_actual_file_without_opening_it(tmp_path, name, value, monkeypatch):
    selected = tmp_path / "selected"
    selected.mkdir()
    monkeypatch.setenv(name, str(selected / value))
    root = tmp_path / "trial"
    _check_databases(root / "data")
    assert not list(selected.iterdir())
    path = selected / "snapshots.sqlite3"
    marker = alias(tmp_path, path, "hardlink")
    with pytest.raises(ValueError, match="storage file"):
        _check_databases(root / "data")
    assert path.samefile(marker) and not marker.read_bytes() and not root.exists()

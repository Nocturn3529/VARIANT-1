"""The previous host must reject a shared store before writing through a trial profile."""

from contextlib import closing
import gc
import sqlite3
import subprocess

import pytest

from chat_goals.store import ChatGoalStore
from chat_sessions.repository import ConversationRepository
from peers.repository import PeerRepository
from session_catalog.catalog import CatalogRepository
from session_catalog.children import ChildSessionManager
from session_catalog.control import ControlPlane
from session_catalog.releases import CatalogReleases
from session_runtime.repository import SessionRuntimeRepository
from tests.test_context_storage import alias
from tests.test_rust_host_profile_owner import command
from work_fabric.repository import WorkRepository


STORES = [
    ("conversations/conversations.sqlite3", ConversationRepository),
    ("work/work.sqlite3", WorkRepository),
    ("astb/astb.sqlite3", ControlPlane),
]


@pytest.mark.parametrize("location,store", STORES)
@pytest.mark.parametrize("kind", ["hardlink", "symlink"])
@pytest.mark.parametrize("suffix", ["", "-wal", "-shm", "-journal"])
def test_initial_and_reopened_profile_store_rejects_shared_file(tmp_path, location, store, kind, suffix):
    path = tmp_path / "profile" / "data" / location
    instance = store(str(path))
    gc.collect()
    if not suffix:
        path.unlink()
    entry = path.with_name(path.name + suffix)
    marker = alias(tmp_path, entry, kind)
    initial = path.read_bytes()
    with pytest.raises(ValueError, match="storage file"):
        store(str(path))
    with pytest.raises(ValueError, match="storage file"):
        with closing(instance._connect()):
            pytest.fail("accepted shared data")
    assert entry.samefile(marker) and not marker.read_bytes()
    assert initial == path.read_bytes()


@pytest.mark.parametrize("location,store", STORES)
def test_no_directory_creation_through_linked_parent(tmp_path, location, store):
    target = tmp_path / "separate"
    target.mkdir()
    link = tmp_path / "private"
    try:
        link.symlink_to(target, target_is_directory=True)
    except OSError as exc:
        pytest.skip(f"symlink unavailable: {exc}")
    with pytest.raises(ValueError, match="storage directory"):
        store(str(link / "new" / location))
    assert not list(target.iterdir())


@pytest.mark.parametrize("store", [
    SessionRuntimeRepository, PeerRepository, ChatGoalStore,
    pytest.param(lambda path: CatalogRepository(path, None), id="catalog"),
    pytest.param(lambda path: ChildSessionManager(path, None, None), id="children"),
    pytest.param(lambda path: CatalogReleases(path, artifact_store=None, mutation=None, catalog_repository=None),
                 id="releases"),
])
def test_additional_store_users_recheck_on_reuse(tmp_path, store):
    path = tmp_path / "profile.sqlite3"
    reader = store(str(path))
    gc.collect()
    marker = alias(tmp_path, tmp_path / "profile.sqlite3-journal", "hardlink")
    with pytest.raises(ValueError, match="storage file"):
        with closing(reader._connect()):
            pytest.fail("accepted a shared rollback journal")
    assert not marker.read_bytes() and path.with_name(path.name + "-journal").samefile(marker)


@pytest.mark.parametrize("location,store", STORES)
@pytest.mark.parametrize("suffix", ["", "-wal"])
def test_direct_python_refuses_before_migrations_or_other_database_writes(tmp_path, location, store, suffix):
    root = tmp_path / "profile Δ"
    path = root / "data" / location
    path.parent.mkdir(parents=True)
    if suffix:
        with closing(sqlite3.connect(path)) as db:
            db.execute("CREATE TABLE earlier(v)")
    entry = path.with_name(path.name + suffix)
    marker = alias(tmp_path, entry, "hardlink")
    initial = path.read_bytes()
    record = root / "python.json"
    args, env = command(root, "python", record)
    result = subprocess.run(args, env=env, cwd=root, timeout=10, capture_output=True)
    assert result.returncode and b"profile database" in result.stderr
    assert b"private-sentinel" not in result.stdout + result.stderr
    assert not record.exists() and not (root / "config/tools.json").exists()
    assert entry.samefile(marker) and not marker.read_bytes() and path.read_bytes() == initial
    assert set((root / "data").rglob("*.sqlite3")) == {path}


@pytest.mark.parametrize("key,service", [
    ("VARIANT1_CONVERSATION_DB", ConversationRepository),
    ("VARIANT1_WORK_DB", WorkRepository),
])
def test_explicit_legacy_paths_are_preserved_and_checked_before_start(tmp_path, key, service, monkeypatch):
    from host_profile_owner import _check_databases

    data = tmp_path / "profile" / "data"
    data.mkdir(parents=True)
    selected = tmp_path / "separate" / "former.sqlite3"
    monkeypatch.setenv(key, str(selected))
    _check_databases(data)
    assert not selected.parent.exists()
    service(data_dir=str(data))
    assert selected.is_file() and not list(data.iterdir())
    gc.collect()
    marker = alias(tmp_path, selected.with_name(selected.name + "-shm"), "hardlink")
    with pytest.raises(ValueError, match="storage file"):
        _check_databases(data)
    assert not marker.read_bytes()


@pytest.mark.parametrize("location,store", STORES)
def test_orphaned_files_never_get_attached_to_new_databases(tmp_path, location, store):
    path = tmp_path / "data" / location
    path.parent.mkdir(parents=True)
    sidecar = path.with_name(path.name + "-wal")
    sidecar.write_bytes(b"incomplete")
    with pytest.raises(ValueError, match="Orphaned"):
        store(str(path))
    assert not path.exists() and sidecar.read_bytes() == b"incomplete"

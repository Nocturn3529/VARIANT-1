"""Browser choices must never write through a linked profile or SQLite sidecar."""

import os
from pathlib import Path

import pytest

from browser_fabric.store import BrowserFabricStore
from tests.test_rust_host import BINARY, native_session, running
from tests.test_rust_host_browser_settings import select


def linked_file(directory, target, kind):
    marker = directory / "unrelated"
    marker.touch()
    if kind == "hardlink":
        os.link(marker, target)
    else:
        try:
            target.symlink_to(marker)
        except PermissionError as exc:
            pytest.skip(f"symlink creation unavailable: {exc}")
    return marker


@pytest.mark.parametrize("kind", ["hardlink", "symlink"])
@pytest.mark.parametrize("suffix", ["", "-wal", "-shm", "-journal"])
def test_python_browser_protects_initial_and_later_opens(tmp_path, kind, suffix):
    db = tmp_path / "local" / "browser-fabric.sqlite3"
    store = BrowserFabricStore(str(db))
    if not suffix:
        db.unlink()
    target = Path(str(db) + suffix)
    marker = linked_file(tmp_path, target, kind)
    before = db.read_bytes()
    with pytest.raises(ValueError, match="storage file"):
        BrowserFabricStore(str(db))
    with pytest.raises(ValueError, match="storage file"):
        store.browser_preference("fixture")
    assert marker.read_bytes() == b"" and marker.samefile(target)
    assert db.read_bytes() == before


def test_python_browser_rejects_aliased_parent_before_creating_subdirectories(tmp_path):
    folder = tmp_path / "private"
    folder.mkdir()
    link = tmp_path / "storage"
    try:
        link.symlink_to(folder, target_is_directory=True)
    except OSError as exc:
        pytest.skip(f"symlink creation unavailable: {exc}")
    with pytest.raises(ValueError, match="storage directory"):
        BrowserFabricStore(data_dir=str(link))
    assert not list(folder.iterdir())


@pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
@pytest.mark.parametrize("kind", ["hardlink", "symlink"])
@pytest.mark.parametrize("suffix", ["", "-wal", "-shm", "-journal"])
def test_live_browser_preferences_refuse_links_before_a_selection(tmp_path, kind, suffix):
    root = tmp_path / "profile"
    root.mkdir()
    with running(root, mode="native") as host, host.ws() as ws:
        chat = native_session(ws)
        db = root / "data" / "browser" / "browser-fabric.sqlite3"
        db.parent.mkdir(parents=True, exist_ok=True)
        if suffix:
            db.touch()
        target = Path(str(db) + suffix)
        marker = linked_file(tmp_path, target, kind)
        before = db.read_bytes()
        reply = select(ws, "save", 0, {"mode": "embedded"}, chat)
        assert (reply["ok"], len(marker.read_bytes())) == (False, 0)
        assert marker.samefile(target) and db.read_bytes() == before
        target.unlink()
        assert select(ws, "allowed", 0, {"mode": "embedded"}, chat)["revision"] == 1
    assert BrowserFabricStore(str(db)).browser_preference(chat)["revision"] == 1

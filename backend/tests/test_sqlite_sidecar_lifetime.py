"""Exercise the last WAL connection closing during a storage path check."""

from pathlib import Path
import stat
from types import SimpleNamespace

import pytest

from execution_hosts.storage_ownership import check_database, check_storage_file
from work_fabric.scope import WorkScope
from work_fabric.service import WorkService


def race(monkeypatch, target, *, mode=stat.S_IFREG, links=0, attributes=0, after=None):
    original = Path.lstat
    observations = []

    def observe(path, *args, **kwargs):
        if path == target:
            observations.append(1)
            if len(observations) == 1:
                if after is not None:
                    after()
                return SimpleNamespace(st_mode=mode, st_nlink=links, st_file_attributes=attributes)
        return original(path, *args, **kwargs)

    monkeypatch.setattr(Path, "lstat", observe)
    return observations


@pytest.mark.parametrize("suffix", ["-wal", "-shm"])
def test_disappearing_wal_file_does_not_lose_a_clarification(monkeypatch, tmp_path, suffix):
    path = (tmp_path / "work.sqlite3").resolve()
    service = WorkService.open(str(path))
    request = service.interactions.create(
        kind="clarification", prompt="Format?", owner_kind="run", owner_id="test",
        scope=WorkScope(chat_id="chat"),
    )
    target = path.with_name(path.name + suffix)
    assert not target.exists()
    observations = race(monkeypatch, target)
    assert service.interactions.get(request.interaction_id) == request
    assert len(observations) == 2
    assert not service.scheduler.running


@pytest.mark.parametrize("mode,links,attributes", [
    (stat.S_IFLNK, 0, 0), (stat.S_IFDIR, 0, 0), (stat.S_IFREG, 0, 0x400),
    (stat.S_IFREG, 2, 0),
])
def test_unsafe_sidecar_cannot_be_accepted_by_disappearing(tmp_path, monkeypatch, mode, links, attributes):
    file = tmp_path.resolve() / "main"
    file.touch()
    seen = race(monkeypatch, file.with_name("main-shm"), mode=mode, links=links, attributes=attributes)
    with pytest.raises(ValueError, match="storage file"):
        check_database(file)
    assert len(seen) == 1


@pytest.mark.parametrize("which", ["database", "journal", "ordinary", "orphan"])
def test_only_wal_files_with_an_existing_owner_are_eligible(tmp_path, monkeypatch, which):
    file = tmp_path.resolve() / "main"
    if which != "orphan":
        file.touch()
    suffix = {"journal": "-journal", "orphan": "-wal", "ordinary": "-shm"}.get(which, "")
    target = file.with_name(file.name + suffix)
    seen = race(monkeypatch, target)
    with pytest.raises(ValueError, match="storage file"):
        if which == "ordinary":
            check_storage_file(target)
        else:
            check_database(file)
    assert len(seen) == 1


@pytest.mark.parametrize("changed", ["sidecar", "database", "removed"])
def test_no_retry_through_a_replacement(tmp_path, monkeypatch, changed):
    file = tmp_path.resolve() / "main"
    file.write_bytes(b"original")
    target = file.with_name("main-wal")

    def replace():
        if changed == "sidecar":
            target.write_bytes(b"other")
        else:
            file.rename(file.with_name("saved"))
            if changed == "database":
                file.write_bytes(b"other")

    race(monkeypatch, target, after=replace)
    with pytest.raises(ValueError, match="storage file"):
        check_database(file)

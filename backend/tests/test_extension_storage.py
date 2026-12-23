"""Private storage checks for both extension catalog entry points."""

from contextlib import closing
import os
from pathlib import Path
import sqlite3

import pytest

from extensions.packages_v2 import create_extension_package_service
from extensions.runtime_v2 import create_extension_v2_runtime


def linked(alias, outside, symlink):
    if symlink:
        try:
            alias.symlink_to(outside, target_is_directory=outside.is_dir())
        except OSError as exc:
            pytest.skip(f"cannot create test symlink: {exc}")
    else:
        os.link(outside, alias)


@pytest.mark.parametrize("create", [create_extension_package_service, create_extension_v2_runtime])
@pytest.mark.parametrize("suffix", ["", "-journal", "-shm", "-wal"])
@pytest.mark.parametrize("symlink", [False, True])
def test_extension_database_link_refused_before_creation(tmp_path, create, suffix, symlink):
    data = tmp_path / "data"
    catalog = data / "extensions/extensions.sqlite3"
    catalog.parent.mkdir(parents=True)
    if suffix:
        catalog.touch()
    outside = tmp_path / "fixture"
    outside.touch()
    alias = catalog.with_name(catalog.name + suffix)
    linked(alias, outside, symlink)
    with pytest.raises(ValueError, match="private regular storage file"):
        create(str(data))
    assert outside.read_bytes() == b"" and alias.samefile(outside)
    assert catalog.read_bytes() == b""


@pytest.mark.parametrize("create", [create_extension_package_service, create_extension_v2_runtime])
@pytest.mark.parametrize("nested", [True, False])
def test_extension_factory_does_not_resolve_linked_directories_first(tmp_path, create, nested):
    outside = tmp_path / "other"
    outside.mkdir()
    data = tmp_path / "data"
    if nested:
        data.mkdir()
    linked(data / "extensions" if nested else data, outside, True)
    with pytest.raises(ValueError, match="storage directory"):
        create(str(data))
    assert not list(outside.iterdir())


def test_extension_catalog_rechecks_aliases_before_reopening(tmp_path):
    service = create_extension_package_service(str(tmp_path / "data"))
    assert service.list_packages() == []
    catalog = Path(service.path)
    other = tmp_path / "alias"
    os.link(catalog, other)
    before = other.read_bytes()
    with pytest.raises(ValueError, match="private regular storage file"):
        service.list_packages()
    assert before == other.read_bytes()
    other.unlink()
    assert service.list_packages() == []
    with closing(sqlite3.connect(catalog)) as db:
        assert db.execute("PRAGMA quick_check").fetchone() == ("ok",)


def test_catalog_closes_every_connection_even_with_a_retained_reference(tmp_path, monkeypatch):
    service = create_extension_package_service(str(tmp_path / "data"))
    opened = []
    original = service._connect

    def track():
        conn = original()
        opened.append(conn)
        return conn

    monkeypatch.setattr(service, "_connect", track)
    assert service.list_packages() == []
    with pytest.raises(RuntimeError, match="cancel write"):
        with service._transaction() as conn:
            conn.execute("INSERT INTO extension_catalog_pointer_v2 VALUES(1,'uncommitted',1)")
            raise RuntimeError("cancel write")
    assert len(opened) == 2
    for db in opened:
        with pytest.raises(sqlite3.ProgrammingError, match="closed"):
            db.execute("SELECT 1")
    with closing(original()) as db:
        assert db.execute("SELECT * FROM extension_catalog_pointer_v2").fetchall() == []

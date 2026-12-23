from contextlib import closing
import json
import sqlite3
from pathlib import Path

import pytest

from extensions.packages_v2 import ExtensionPackageError, create_extension_package_service


def _source(root, version):
    path = root / version
    path.mkdir()
    (path / "SKILL.md").write_text(f"Demo {version}", encoding="utf-8")
    (path / "variant1.plugin.json").write_text(json.dumps({
        "schema_version": 2, "id": "demo.skill", "name": "Demo", "version": version,
        "contributes": {"skills": [{"id": "demo", "path": "SKILL.md"}]},
    }), encoding="utf-8")
    return path


@pytest.fixture
def mixed(tmp_path):
    packages = create_extension_package_service(str(tmp_path / "data"))
    old = _source(tmp_path, "1.0.0")
    new = _source(tmp_path, "2.0.0")
    first = packages.install(str(old))
    packages.pin("legacy", "demo.skill")
    packages.install(str(new))
    packages.pin("peer", "demo.skill")
    packages.dev_mount(str(old), chat_id="old-mount")
    packages.dev_mount(str(new), chat_id="peer-mount")
    with closing(sqlite3.connect(packages.path)) as db, db:
        db.executescript("""
            CREATE TABLE extension_skill_source(skill_key TEXT PRIMARY KEY, package_id TEXT, package_digest TEXT);
            CREATE TABLE extension_skill_usage(skill_key TEXT REFERENCES extension_skill_source(skill_key));
            CREATE TABLE extension_skill_proposal(content BLOB);
            INSERT INTO extension_skill_proposal VALUES(X'00ff');
        """)
        db.execute("INSERT INTO extension_skill_source VALUES('demo','demo.skill',?)", (first["package_digest"],))
        db.execute("INSERT INTO extension_skill_usage VALUES('demo')")
    return packages, old, new, first


def _snapshot(packages):
    with sqlite3.connect(packages.path) as db:
        return tuple(db.iterdump())


def test_archive_keeps_source_and_unrelated_grants_and_is_repeatable(mixed):
    packages, old, new, first = mixed
    with sqlite3.connect(packages.path) as db:
        db.execute("CREATE TABLE extension_app_source(package_id TEXT, package_version TEXT)")
        db.execute("INSERT INTO extension_app_source VALUES('demo.skill','1.0.0')")
        events = db.execute("SELECT * FROM extension_event_v2").fetchall()
    assert packages.retire_legacy_catalog() == ["demo.skill"]
    before = _snapshot(packages)
    assert packages.retire_legacy_catalog() == []
    assert _snapshot(packages) == before
    for source in (old, new, Path(first["source_path"])):
        assert (source / "SKILL.md").is_file()
    with sqlite3.connect(packages.path) as db:
        assert db.execute("PRAGMA foreign_key_check").fetchall() == []
        assert db.execute("SELECT * FROM extension_event_v2").fetchall() == events
        assert db.execute("SELECT * FROM retired_extension_skill_proposal").fetchall() == [(b"\0\xff",)]
        assert db.execute("SELECT version FROM extension_retired_package_v2").fetchall() == [("1.0.0",)]
        assert db.execute("SELECT chat_id FROM extension_pin_v2").fetchall() == [("peer",)]
        assert db.execute("SELECT chat_id FROM extension_dev_mount_v2").fetchall() == [("peer-mount",)]
        assert db.execute("SELECT predecessor_digest FROM extension_activation_v2").fetchone() == ("",)
        db.execute("INSERT INTO extension_package_v2 SELECT * FROM extension_retired_package_v2")
    with pytest.raises(ExtensionPackageError, match="archived"):
        packages.retire_legacy_catalog()


@pytest.mark.parametrize(("failure", "diagnostic"), [
    ("UPDATE extension_skill_source SET package_digest=NULL", "multiple revisions"),
    ("UPDATE extension_skill_source SET package_digest='missing'", "installed revision"),
    ("UPDATE extension_package_v2 SET source_manifest_json='[]'", "source digest"),
    ("UPDATE extension_dev_mount_v2 SET package_id='other.plugin'", "grants"),
    ("CREATE TABLE retired_extension_skill_source(other TEXT)", "archive failed"),
    ("CREATE TABLE extension_test_v2(k TEXT REFERENCES extension_skill_source(skill_key))", "foreign key"),
    ("CREATE TRIGGER abort_move BEFORE DELETE ON extension_package_v2 BEGIN SELECT RAISE(ABORT,'stop'); END", "archive failed"),
    ("CREATE TRIGGER skip_move BEFORE DELETE ON extension_package_v2 BEGIN SELECT RAISE(IGNORE); END", "archive changes"),
    ("CREATE TRIGGER extra_move AFTER DELETE ON extension_package_v2 BEGIN DELETE FROM extension_event_v2; END", "archive changes"),
])
def test_unsafe_python_first_archive_preserves_all_tables(mixed, failure, diagnostic):
    packages, old, _, first = mixed
    with sqlite3.connect(packages.path) as db:
        db.execute(failure)
    before = _snapshot(packages)
    with pytest.raises(ExtensionPackageError, match=diagnostic):
        packages.retire_legacy_catalog()
    assert _snapshot(packages) == before
    assert (old / "SKILL.md").is_file()
    assert (Path(first["source_path"]) / "SKILL.md").is_file()

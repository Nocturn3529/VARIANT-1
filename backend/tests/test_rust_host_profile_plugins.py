"""Inspect a stopped plugin catalog without importing a plugin or resolving a source folder."""

from contextlib import closing
import sqlite3

import pytest

from extensions.packages_v2 import create_extension_package_service
from tests.test_context_storage import alias
from tests.test_legacy_extension_archive import _source, mixed
from tests.test_rust_host import BINARY
from tests.test_rust_host_profile_check import check

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


@pytest.fixture
def profile(tmp_path):
    (tmp_path / "config").mkdir()
    (tmp_path / "config/llm_config.json").write_text("{}")
    return tmp_path


@pytest.mark.parametrize("suffix", ["", "-shm", "-wal", "-journal"])
@pytest.mark.parametrize("kind", ["hardlink", "symlink"])
def test_reject_linked_extension_catalog(tmp_path, profile, suffix, kind):
    path = profile / "data/extensions/extensions.sqlite3"
    if suffix:
        create_extension_package_service(str(profile / "data"))
    else:
        path.parent.mkdir(parents=True)
    linked = path.with_name(path.name + suffix)
    marker = alias(tmp_path, linked, kind)
    assert check(profile, blocked=True)["reason"] == "check_extension_store"
    assert marker.read_bytes() == b"" and marker.samefile(linked)


def test_report_enabled_plugins_and_reject_missing_revisions(profile):
    packages = create_extension_package_service(str(profile / "data"))
    checked = check(profile, upgrade=True)
    assert checked["verified_upgrades"] == ["extensions"]
    assert "review_active_plugins" not in checked["warnings"]
    source = _source(profile, "1.0.0")
    packages.install(str(source))
    packages.pin("private-sentinel", "demo.skill")
    packages.dev_mount(str(source), chat_id="private-sentinel-mount")
    source.rename(profile / "unavailable")
    checked = check(profile, upgrade=True)
    assert checked["stores"]["extensions"] == {
        "packages": 1, "activations": 1, "pins": 1, "development_mounts": 1,
    }
    assert "review_active_plugins" in checked["warnings"]
    assert "archive_legacy_plugins" not in checked["warnings"]
    with closing(sqlite3.connect(packages.path)) as db:
        db.execute("UPDATE extension_pin_v2 SET package_digest='missing'")
        db.commit()
    assert check(profile, blocked=True, upgrade=True)["reason"] == "extension_upgrade_failed"


def test_preview_legacy_archive_does_not_retire_original(profile, mixed):
    packages, _, _, _ = mixed
    checked = check(profile, upgrade=True)
    assert "extensions" in checked["verified_upgrades"]
    assert "archive_legacy_plugins" in checked["warnings"]
    assert checked["stores"]["extensions"]["pins"] == 2
    with closing(sqlite3.connect(packages.path)) as db:
        assert db.execute("SELECT count(*) FROM extension_skill_source").fetchone() == (1,)
        assert db.execute("SELECT count(*) FROM extension_package_v2").fetchone() == (2,)
        db.execute("CREATE TABLE retired_extension_skill_source(package_id TEXT)")
        db.commit()
    assert check(profile, blocked=True, upgrade=True)["reason"] == "extension_upgrade_failed"


def test_unrelated_sqlite_file_is_never_an_empty_catalog(profile):
    path = profile / "data/extensions/extensions.sqlite3"
    path.parent.mkdir(parents=True)
    with closing(sqlite3.connect(path)) as db:
        db.execute("CREATE TABLE unrelated(payload TEXT)")
    assert check(profile, blocked=True)["reason"] == "check_extension_store"

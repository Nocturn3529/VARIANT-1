"""Validate both native worker folders on stopped profiles and before host setup."""

import os
from pathlib import Path

import pytest

from tests import test_rust_host as api
from tests.test_rust_host_profile_check import check, snapshot
from tests.test_rust_host_profile_databases import rejected

pytestmark = pytest.mark.skipif(not api.BINARY, reason="requires a Rust host executable")
FOLDERS = ["kernels", "mutation-workers"]


@pytest.mark.parametrize("name", FOLDERS)
@pytest.mark.parametrize("mode", ["native", "native-trial"])
@pytest.mark.parametrize("entry", ["file", "linked"])
def test_worker_directory_refused_before_database_creation(tmp_path, name, mode, entry):
    profile = tmp_path / "profile"
    directory = profile / "data/astb" / name
    directory.parent.mkdir(parents=True)
    api.environment(profile, os.getpid())
    outside = tmp_path / "private-sentinel"
    outside.mkdir()
    (outside / "kept").write_bytes(b"fixture")
    if entry == "file":
        directory.write_bytes(b"not a directory")
    else:
        if os.name == "nt":
            pytest.skip("creating Windows symlinks can require elevation")
        directory.symlink_to(outside, target_is_directory=True)
    before = snapshot(outside)
    for upgrade in (False, True):
        assert check(profile, blocked=True, upgrade=upgrade)["reason"] == "profile_busy_or_unsafe"
    host = api.Host(profile, os.getpid(), mode)
    try:
        assert host.proc.wait(timeout=10) == 78
        assert not host.record.exists()
        assert b"private-sentinel" not in host.log.read_bytes()
    finally:
        host.close()
    assert not list((profile / "data").rglob("*.sqlite3"))
    assert snapshot(outside) == before


@pytest.mark.parametrize("name", FOLDERS)
@pytest.mark.parametrize("relative", [Path("."), Path("unexpected.sqlite3")])
def test_worker_folders_reserved_from_custom_databases(tmp_path, name, relative):
    target = tmp_path / "data/astb" / name
    rejected(tmp_path, VARIANT1_WORK_DB=str(target / relative))
    assert not target.exists()


@pytest.mark.parametrize("present", [True, False])
def test_absent_or_ordinary_worker_folders_do_not_block_a_trial(tmp_path, present):
    profile = tmp_path / "trial"
    profile.mkdir()
    api.environment(profile, os.getpid())
    if present:
        for scope in FOLDERS:
            folder = profile / "data/astb" / scope
            folder.mkdir(parents=True)
            (folder / "kept").write_bytes(b"fixture")
    check(profile, upgrade=True)
    assert (profile / "data").exists() == present
    with api.running(profile, mode="native-trial") as host:
        host.shutdown()
    for scope in FOLDERS:
        folder = profile / "data/astb" / scope
        assert folder.is_dir()
        if present:
            assert (folder / "kept").read_bytes() == b"fixture"
    check(profile, upgrade=True)

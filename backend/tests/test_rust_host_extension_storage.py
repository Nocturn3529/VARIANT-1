"""Reject storage aliases before opening an extension catalog on a disposable profile."""

import os

import pytest

from tests.test_rust_host import BINARY, Host

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


@pytest.mark.parametrize("mode", ["native", "native-trial"])
@pytest.mark.parametrize("suffix", ["", "-journal", "-shm", "-wal"])
@pytest.mark.parametrize("kind", ["hardlink", "symlink"])
def test_extension_storage_alias_is_rejected_before_open(tmp_path, mode, suffix, kind):
    profile = tmp_path / "profile"
    directory = profile / "data/extensions"
    directory.mkdir(parents=True)
    catalog = directory / "extensions.sqlite3"
    external = tmp_path / "empty-fixture"
    external.touch()
    alias = directory / (catalog.name + suffix)
    if suffix:
        catalog.touch()
    if kind == "symlink":
        try:
            alias.symlink_to(external)
        except OSError as exc:
            pytest.skip(f"cannot create a test symlink: {exc}")
    else:
        os.link(external, alias)
    host = Host(profile, None, mode)
    try:
        assert host.proc.wait(timeout=15) != 0
        assert "storage file" in host.log.read_text(errors="replace")
        assert external.read_bytes() == b""
        assert alias.samefile(external)
        assert catalog.read_bytes() == b""
    finally:
        host.close()

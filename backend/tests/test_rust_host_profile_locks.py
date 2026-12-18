"""Standalone owners must retire before preflight or backup."""

import os

import pytest

from tests.test_rust_host import BINARY
from tests.test_rust_host_profile_check import check
from tests.test_rust_host_profile_copy import transfer


pytestmark = pytest.mark.skipif(not BINARY or os.name != "posix", reason="native POSIX ownership fixture")


@pytest.mark.parametrize("name", [
    "desktop.lock", "desktop.window.lock", "config/llm_config.json.lock", "config/tools.json.lock",
    "config/.native-messaging.lock", "data/work/.native-work.lock",
])
def test_held_component_lock_blocks_profile_handoff(tmp_path, name):
    import fcntl

    root = tmp_path / "original"
    other = tmp_path / "backup"
    config = root / "config"
    config.mkdir(parents=True)
    (config / "llm_config.json").write_text("{}")
    lock = root / name
    lock.parent.mkdir(exist_ok=True, parents=True)
    lock.write_bytes(b"")
    with lock.open("rb") as handle:
        fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        assert check(root, blocked=True)["reason"] == "profile_busy_or_unsafe"
        assert transfer(root, other, blocked=True)["reason"] == "profile_busy_or_unsafe"
        assert not other.exists()
    report = check(root)
    assert report["host_locks_verified"] is False
    assert "legacy_ownership_unverified" in report["warnings"]
    transfer(root, other)
    with (other / name).open("rb") as handle:
        fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        assert check(root, copy=other, blocked=True)["reason"] == "copy_unavailable"

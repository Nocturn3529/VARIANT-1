"""A stopped check must report the Unix settings permissions checked at startup."""

import os
from stat import S_IMODE

import pytest

from tests.test_rust_host import BINARY, running
from tests.test_rust_host_onboarding import refused
from tests.test_rust_host_profile_check import check
from tests.test_rust_host_profile_copy import transfer
from tests.test_rust_host_profile_payloads import conversation

pytestmark = pytest.mark.skipif(os.name != "posix" or not BINARY, reason="requires a Unix native host")

ROOT = "profile_directory_permissions"
CONFIG = "config_directory_permissions"


def profile(path, root_mode, config_mode):
    path.mkdir(mode=0o700)
    config = path / "config"
    config.mkdir()
    (config / "llm_config.json").write_bytes(b'{"test":"private-sentinel"}')
    config.chmod(config_mode)
    data = path / "data"
    data.mkdir()
    for name in (".host-lifecycle.lock", ".host-writer.lock"):
        (data / name).touch()
    path.chmod(root_mode)
    return path


def modes(path):
    return S_IMODE(path.stat().st_mode), S_IMODE((path / "config").stat().st_mode)


@pytest.mark.parametrize("root_mode, config_mode, expected", [
    (0o700, 0o700, []),
    (0o750, 0o755, []),
    (0o755, 0o750, []),
    (0o700, 0o775, [CONFIG]),
    (0o700, 0o702, [CONFIG]),
    (0o775, 0o700, [ROOT]),
    (0o702, 0o700, [ROOT]),
    (0o777, 0o777, [ROOT, CONFIG]),
])
def test_check_matches_native_directory_rule_without_changes(tmp_path, root_mode, config_mode, expected):
    original = profile(tmp_path / "profile Ω", root_mode, config_mode)
    for upgrade in (False, True):
        report = check(original, upgrade=upgrade)
        assert report["status"] == ("review" if expected else "ok")
        assert report["warnings"] == expected
        assert modes(original) == (root_mode, config_mode)


def test_permission_warnings_preserve_copy_and_refer_to_the_correct_profile(tmp_path):
    original = profile(tmp_path / "original", 0o775, 0o775)
    conversation(original)
    trial = tmp_path / "trial"
    assert transfer(original, trial)["warnings"] == [ROOT, CONFIG]
    assert check(original, copy=trial)["warnings"] == [ROOT, CONFIG]
    forward = check(original, history=trial, upgrade=True)
    assert forward["warnings"] == [ROOT, CONFIG]
    assert forward["trial_profile"]["warnings"] == []
    reverse = check(trial, history=original, upgrade=True)
    assert reverse["warnings"] == ["trial_needs_review"]
    assert reverse["trial_profile"]["warnings"] == [ROOT, CONFIG]
    assert modes(original) == (0o775, 0o775)
    assert modes(trial) == (0o700, 0o700)


def test_native_start_refuses_group_write_and_accepts_private_copy(tmp_path):
    shared = profile(tmp_path / "shared", 0o700, 0o775)
    private = tmp_path / "private copy"
    assert transfer(shared, private)["warnings"] == [CONFIG]
    assert modes(private) == (0o700, 0o700)
    assert check(private, upgrade=True)["warnings"] == []
    assert refused(shared, b"invalid native profile entry") == 77
    assert sorted(p.name for p in (shared / "config").iterdir()) == ["llm_config.json"]
    with running(private, mode="native") as host:
        host.shutdown()
    assert modes(shared) == (0o700, 0o775)
    assert modes(private) == (0o700, 0o700)


def test_native_start_refuses_group_writable_profile_root(tmp_path):
    shared = profile(tmp_path / "shared", 0o775, 0o700)
    assert refused(shared, b"invalid native profile entry") == 77
    assert sorted(p.name for p in (shared / "config").iterdir()) == ["llm_config.json"]
    assert modes(shared) == (0o775, 0o700)


def test_unrelated_config_entry_retains_general_error(tmp_path):
    original = profile(tmp_path / "original", 0o700, 0o700)
    target = original / "config" / "tools.json"
    target.mkdir()
    assert refused(original, b"invalid native profile entry") == 1
    assert target.is_dir()

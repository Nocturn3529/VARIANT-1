"""Stopped profile checks flag a saved custom notebook worker without resolving it."""

import json

import pytest

from tests.test_rust_host import BINARY
from tests.test_rust_host_profile_check import check
from tests.test_rust_host_profile_copy import transfer

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native host")


def _profile(tmp_path, kernel):
    profile = tmp_path / "original Ω"
    config = profile / "config"
    config.mkdir(parents=True)
    (config / "llm_config.json").write_text(
        json.dumps({"action_surface": {"kernel": kernel}}), encoding="utf-8")
    return profile


@pytest.mark.parametrize("form", ["relative", "drive", "missing", "present"])
def test_worker_selection_follows_the_copy_without_printing_the_path(tmp_path, form):
    worker = tmp_path / "private-sentinel"
    if form == "present":
        worker.write_bytes(b"fixture")
    path = {"relative": "./private-sentinel", "drive": r"C:\private-sentinel\worker.exe"}.get(form, str(worker))
    original = _profile(tmp_path, {"worker_executable": f" \t{path}  "})
    trial = tmp_path / "copy"
    for report in (check(original), transfer(original, trial), check(trial, upgrade=True)):
        assert report["warnings"].count("custom_kernel_worker") == 1
    assert check(original)["warnings"] == check(trial)["warnings"]
    if form == "present":
        assert worker.read_bytes() == b"fixture"
    else:
        assert not worker.exists()


@pytest.mark.parametrize("kernel", [{}, {"worker_executable": ""}, {"worker_executable": "\t \u2003\n"}])
def test_inherited_worker_has_no_override_warning(tmp_path, kernel):
    profile = _profile(tmp_path, kernel)
    assert "custom_kernel_worker" not in check(profile, upgrade=True)["warnings"]


@pytest.mark.parametrize("value", [None, False, 3, 3.5, [], {"path": "private-sentinel"}])
def test_malformed_worker_selection_is_blocked_before_copy(tmp_path, value):
    profile = _profile(tmp_path, {"worker_executable": value})
    assert check(profile, blocked=True)["reason"] == "configuration_unavailable"
    trial = tmp_path / "not-created"
    assert transfer(profile, trial, blocked=True)["reason"] == "configuration_unavailable"
    assert not trial.exists()


@pytest.mark.parametrize("kernel", [
    [],
    {"cpu_percent": 101},
    {"max_boot_concurrency": 0},
    {"boot_timeout_s": -1},
    {"max_live_kernels": True},
    {"max_live_kernels": 2**64 - 1},
    {"bridge_max_frame_bytes": 1023},
    {"worker_stream_chunk_bytes": 0},
    {"worker_stream_cell_bytes": 0},
    {"worker_rich_message_bytes": 0},
    {"runtime_profile": "private-sentinel"},
    {"local_fanout": 0},
    {"cloud_fanout": 65},
    {"checkpoint": {"enabled": "yes"}},
    {"checkpoint": {"reasons": [None]}},
])
def test_profile_check_uses_startup_kernel_limits_before_copy(tmp_path, kernel):
    profile = _profile(tmp_path, kernel)
    assert check(profile, blocked=True)["reason"] == "configuration_unavailable"
    trial = tmp_path / "copy"
    assert transfer(profile, trial, blocked=True)["reason"] == "configuration_unavailable"
    assert not trial.exists()


@pytest.mark.parametrize("surface", [
    {"stop_new_kernels": 1},
    {"freeze_mutation": "false"},
    {"execution_limits": {"per_chat": -1}},
    {"execution_limits": {"other": 1}},
])
def test_invalid_control_defaults_and_execution_limits_block_the_upgrade(tmp_path, surface):
    profile = _profile(tmp_path, {})
    (profile / "config/llm_config.json").write_text(json.dumps({"action_surface": surface}), encoding="utf-8")
    assert check(profile, upgrade=True, blocked=True)["reason"] == "configuration_unavailable"


@pytest.mark.parametrize("kernel", [
    None,
    {"runtime_profile": " DATA.v1 ", "max_live_kernels": 0, "bridge_max_frame_bytes": 1024},
    {"cpu_percent": 100, "local_fanout": 64, "cloud_fanout": 1, "unused_key": 1},
    {"checkpoint": {"enabled": False, "reasons": None}, "idle_lifetime_s": 0},
])
def test_profile_check_accepts_supported_settings_without_a_worker(tmp_path, kernel):
    profile = _profile(tmp_path, kernel)
    assert check(profile, upgrade=True)["verified_upgrades"] == []
    assert not (profile / "data").exists()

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

"""Stopped checks flag uninspected settings without opening alternate locations."""

import json
import os
import shutil
import subprocess

import pytest

from tests.test_rust_host import BINARY
from tests.test_rust_host_profile_check import snapshot


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")

SETTINGS = {
    "VARIANT1_CONFIG": "config",
    "VARIANT1_AUTOMATIONS": "config/automations.json",
    "VARIANT1_LLM_CONFIG": "config/llm_config.json",
    "VARIANT1_MESSAGING_CONFIG": "config/messaging.json",
    "VARIANT1_TOOLS_CONFIG": "config/tools.json",
}
DATABASES = {"VARIANT1_DESKTOP_FABRIC_DB": "data/desktop/desktop-fabric.sqlite3"}


@pytest.fixture
def original(tmp_path):
    profile = tmp_path / "original Ω"
    (profile / "config").mkdir(parents=True)
    (profile / "config/llm_config.json").write_text("{}")
    (profile / "data").mkdir()
    for lock in (".host-writer.lock", ".host-lifecycle.lock"):
        (profile / "data" / lock).touch()
    return profile


def inspect(profile, overrides, *args):
    before = snapshot(profile.parent)
    env = {key: os.environ[key] for key in ("PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP", "TMPDIR")
           if key in os.environ}
    env.update(HOME=str(profile.parent), USERPROFILE=str(profile.parent))
    run = subprocess.run(
        [BINARY, "--check-profile", profile, "--verify-upgrade", *args],
        env={**env, **overrides}, cwd=profile.parent, capture_output=True, timeout=15, check=True,
    )
    assert snapshot(profile.parent) == before
    assert not run.stderr and b"private-sentinel" not in run.stdout
    assert b"VARIANT1_" not in run.stdout
    return json.loads(run.stdout)


@pytest.mark.parametrize("key", [*SETTINGS, *DATABASES])
def test_custom_location_is_only_a_warning(original, key):
    other = original.parent / "private-sentinel"
    other.write_bytes(b"invalid as either SQLite or JSON")
    report = inspect(original, {key: str(other)})
    warning = "custom_settings_locations" if key in SETTINGS else "custom_database_locations"
    assert report["status"] == "review"
    assert report["warnings"] == [warning]
    assert report["stores"] == {} and report["verified_upgrades"] == []


@pytest.mark.parametrize("value", ["1", " TRUE ", "\tYeS\n", "on", "\x1fON\x1c"])
def test_python_development_reset_matches_startup(original, value):
    report = inspect(original, {"VARIANT1_DEV_RESET": value})
    assert report["status"] == "review"
    assert report["warnings"] == ["python_dev_reset"]


@pytest.mark.parametrize("reset", ["", "0", "off", "false", "yes-please", "private-sentinel"])
def test_disabled_reset_and_standard_locations_stay_quiet(original, reset):
    paths = {key: str(original / path) for key, path in {**SETTINGS, **DATABASES}.items()}
    for values in (paths, dict.fromkeys(paths, "")):
        report = inspect(original, {**values, "VARIANT1_DEV_RESET": reset})
        assert report["warnings"] == [] and report["status"] == "ok"


def test_relative_and_multiple_selectors_report_each_category_once(original):
    opts = dict.fromkeys([*SETTINGS, *DATABASES, "VARIANT1_WORK_DB"], "private-sentinel")
    report = inspect(original, {**opts, "VARIANT1_DEV_RESET": "true"})
    assert report["warnings"] == ["custom_database_locations", "custom_settings_locations", "python_dev_reset"]


def test_original_selectors_are_not_defaults_in_another_copy(original):
    from chat_sessions.repository import ConversationRepository

    ConversationRepository(path=str(original / "data/conversations/conversations.sqlite3"))
    trial = original.parent / "copy"
    shutil.copytree(original, trial)
    paths = {key: str(original / path) for key, path in SETTINGS.items()}
    report = inspect(original, paths, "--verify-history", trial)
    assert report["warnings"] == ["trial_needs_review"]
    assert report["trial_profile"]["warnings"] == ["custom_settings_locations"]
    assert report["status"] == report["trial_profile"]["status"] == "review"

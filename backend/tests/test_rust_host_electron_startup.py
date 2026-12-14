"""Review saved Electron startup choices without querying the operating system."""

import json

import pytest

from tests.test_rust_host import BINARY
from tests.test_rust_host_profile_check import check
from tests.test_rust_host_profile_copy import transfer

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


@pytest.fixture
def saved(tmp_path):
    root = tmp_path.resolve() / "source"
    (root / "config").mkdir(parents=True)
    (root / "config/llm_config.json").write_text("{}")
    (root / "data").mkdir()
    return root, root / "config/settings.json"


@pytest.mark.parametrize("at_login, hidden", [(True, True), (True, False), (False, True), (False, False)])
def test_saved_electron_startup_flags_survive_a_copy_without_changing_either_profile(saved, at_login, hidden):
    root, settings = saved
    raw = json.dumps({"general": {"autoStart": at_login, "startHidden": hidden, "name": "private-sentinel"}})
    settings.write_text(raw)
    copy = root.parent / "copy"
    for report in (check(root), transfer(root, copy), check(root, copy=copy, upgrade=True)):
        assert ("electron_login_preference" in report["warnings"]) is at_login
        assert ("electron_start_hidden" in report["warnings"]) is hidden
        assert "review_electron_startup" not in report["warnings"]
        assert "private-sentinel" not in json.dumps(report)
    assert (copy / "config/settings.json").read_text() == raw


@pytest.mark.parametrize("raw", [None, "{}", '{"general":{"autoStart":1,"startHidden":"true"}}'])
def test_no_saved_startup_opt_in_for_missing_or_non_boolean_preferences(saved, raw):
    root, settings = saved
    if raw is not None:
        settings.write_text(raw)
    assert not any("electron" in w for w in check(root)["warnings"])


def test_unreadable_optional_preferences_prompt_review_without_repair(saved):
    root, settings = saved
    settings.write_text('{"private-sentinel":')
    report = check(root)
    assert report["status"] == "review"
    assert "review_electron_startup" in report["warnings"]
    assert not {"electron_login_preference", "electron_start_hidden"} & set(report["warnings"])

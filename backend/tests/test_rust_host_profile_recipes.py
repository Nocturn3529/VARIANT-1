"""Read saved launch preferences without contacting a model server or editing the profile."""

import json

import pytest

from tests.test_rust_host import BINARY
from tests.test_rust_host_profile_check import check
from tests.test_rust_host_profile_copy import transfer


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


@pytest.fixture
def recipes(tmp_path):
    root = tmp_path.resolve() / "source"
    (root / "config").mkdir(parents=True)
    (root / "config/llm_config.json").write_text("{}")
    saved = root / "data/inference/recipes.json"
    saved.parent.mkdir(parents=True)
    return root, saved


def test_profile_counts_saved_autostarts_without_evaluating_or_exposing_targets(recipes):
    root, saved = recipes
    rows = [
        {"id": "private-sentinel", "runtime_id": "llamacpp", "autostart": True},
        {"id": "remote", "node_id": "private-sentinel", "autostart": True},
        {"id": "disabled", "autostart": False},
        {"id": "manual"},
    ]
    saved.write_text(json.dumps({"version": 1, "items": rows}))
    copy = root.parent / "copy"
    for report in (check(root), transfer(root, copy), check(root, copy=copy, upgrade=True)):
        assert "model_recipe_autostart" in report["warnings"]
        assert report["autostart_recipes"] == 2
        assert "local_model_prewarm" not in report["warnings"]
    saved.write_text(json.dumps({"version": 1, "items": rows[2:]}))
    after = check(root)
    assert "model_recipe_autostart" not in after["warnings"]
    assert "autostart_recipes" not in after


@pytest.mark.parametrize("document", [
    {"version": 2, "items": []},
    {"version": 1, "items": [{"id": "private-sentinel", "autostart": "false"}]},
    {"version": 1, "items": {}},
])
def test_unrecognized_preferences_require_review_without_guessing_a_count(recipes, document):
    root, saved = recipes
    saved.write_text(json.dumps(document))
    report = check(root)
    assert "review_inference_recipes" in report["warnings"]
    assert "autostart_recipes" not in report


def test_unreadable_recipe_store_never_reports_an_empty_inventory(recipes):
    root, saved = recipes
    saved.write_text('{"items": [')
    assert check(root, blocked=True)["reason"] == "inference_recipes_unavailable"
    copy = root.parent / "copy"
    assert transfer(root, copy, blocked=True)["reason"] == "inference_recipes_unavailable"
    assert not copy.exists()

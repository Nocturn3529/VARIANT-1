"""Compare passive provider metadata on fresh and imported profiles."""

import json

import pytest

from model_providers.builtin import builtin_profiles
from tests.test_rust_host import BINARY, ROOT, running
from tests.test_rust_host_provider_setup import config

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")

SEPARATE_ACCOUNTS = {
    "google-antigravity", "openai-codex", "minimax-oauth", "minimax-oauth-cn",
    "azure-foundry", "ollama", "hermes", "lmstudio",
}
ADAPTERS = {
    ("anthropic", ""): "anthropic.messages",
    ("gemini", ""): "gemini.generate_content",
    ("openai", ""): "openai.chat_completions",
    ("openai", "responses"): "openai.responses",
}


def inventory(root, mode):
    with running(root, mode=mode) as host:
        with host.ws() as ws:
            first = config(ws)["providers"]
            assert first == config(ws)["providers"]
        host.shutdown()
    rows = {row["name"]: row for row in first}
    assert len(rows) == len(first)
    return rows


@pytest.mark.parametrize("mode", ["native", "native-trial"])
def test_fixed_key_providers_report_their_api_even_before_model_selection(tmp_path, mode):
    rows = inventory(tmp_path, mode)
    profiles = {p.name: p for p in builtin_profiles() if p.name not in SEPARATE_ACCOUNTS}
    assert len(profiles) == 39
    expected = {}
    actual = {}
    for name, profile in profiles.items():
        row = rows[name]
        assert row["origin"] == "builtin" and row["custom"] is False
        assert row["display_name"] == profile.display_name
        assert row["base_url"] == profile.base_url
        assert row["supports_reasoning"] is profile.supports_reasoning
        assert row["supports_vision"] is profile.supports_vision
        assert row["configured"] is False and row["credential_count"] == 0
        assert row["auth_style"] == "api_key"
        selected = profile.for_model(row["model"])
        expected[name] = ADAPTERS[selected.api_style, selected.wire_transport]
        actual[name] = row["api_style"]
    assert actual == expected


@pytest.mark.parametrize("model", ["gpt-fixture", "claude-fixture", "gemini-fixture", "qwen3.8-max", "other"])
def test_saved_model_controls_the_displayed_adapter_without_connecting(tmp_path, model):
    data = json.loads((ROOT / "config" / "llm_config.default.json").read_text(encoding="utf-8"))
    profiles = [p for p in builtin_profiles() if p.name in {"opencode-zen", "opencode-go"}]
    assert len(profiles) == 2
    for profile in profiles:
        data["cloud"][profile.name + "_model"] = model
    folder = tmp_path / "config"
    folder.mkdir()
    (folder / "llm_config.json").write_text(json.dumps(data), encoding="utf-8")
    rows = inventory(tmp_path, "native")
    for profile in profiles:
        row = rows[profile.name]
        selected = profile.for_model(model)
        assert row["model"] == model
        assert row["api_style"] == ADAPTERS[selected.api_style, selected.wire_transport]
        assert row["base_url"] == profile.base_url
        assert row["configured"] is False and row["credential_count"] == 0

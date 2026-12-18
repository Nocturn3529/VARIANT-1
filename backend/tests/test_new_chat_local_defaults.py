"""New chat routing on rollback must preserve an unavailable local choice."""

from types import SimpleNamespace
from unittest.mock import Mock

import pytest

from model_runtime import new_chat


@pytest.mark.parametrize("settings", [
    {"local": {"model": "removed.gguf"}},
    {"local": {"model": None}},
    {"local": {"mmproj": "removed-vision.gguf"}},
    {"local": {"autostart": False}},
    {"local": {"autostart": "false"}},
    {"local": None},
    {"inference": {"runtime": "unrecognized"}},
    {"inference": {"runtime": "vllm"}},
    {"inference": {"runtimes": {"llamacpp": {"model": "missing"}}}},
    {"inference": {"runtimes": None}},
])
def test_preserve_local_selection_before_consulting_cloud_accounts(settings, tmp_path, monkeypatch):
    connected = Mock(return_value={"mode": "cloud", "provider": "fixture", "model": "fixture"})
    monkeypatch.setattr(new_chat, "_connected_default", connected)
    path = str(tmp_path / "removed.gguf") if (settings.get("local") or {}).get("model") else ""
    router = SimpleNamespace(mode="local", cfg=settings, inference_runtime_id="llamacpp",
                             engine=SimpleNamespace(model=path, binary=""), engine_ready=False)
    assert new_chat.new_chat_default(router) == (
        {"mode": "local", "provider": "local", "model": path}, "configured",
    )
    connected.assert_not_called()


def test_empty_shipped_model_template_can_use_a_connected_account(monkeypatch):
    route = {"mode": "cloud", "provider": "fixture", "model": "fixture"}
    connected = Mock(return_value=route)
    monkeypatch.setattr(new_chat, "_connected_default", connected)
    settings = {
        "local": {"model": "", "mmproj": "", "autostart": True},
        "inference": {"runtime": "llamacpp", "runtimes": {"vllm": {"model": ""}}},
    }
    router = SimpleNamespace(mode="local", cfg=settings, inference_runtime_id="llamacpp",
                             engine=SimpleNamespace(model="", binary=""), engine_ready=False)
    assert new_chat.new_chat_default(router) == (route, "fallback")
    connected.assert_called_once_with(router)

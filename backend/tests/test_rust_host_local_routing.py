"""A saved local-only selection should never invite a silent cloud substitute."""

import json
from types import SimpleNamespace

import pytest

from model_runtime.external_runtime import ExternalOpenAIRuntime
from model_runtime.new_chat import new_chat_default
from tests.test_rust_host import finish, frame, native_session, provider, running, submit
from tests.test_rust_host_budget import options, pytestmark, with_deepseek
from tests.test_rust_host_local import local, select, simulator


def configure(tmp_path, provider, runtime):
    path = tmp_path / "config/llm_config.json"
    settings = json.loads(path.read_bytes())
    settings.update(mode="local", local={}, inference={
        "runtime": runtime,
        "runtimes": {runtime: {"endpoint": "http://127.0.0.1:1", "model": "fixture-local"}},
    })
    with_deepseek(settings, provider)
    provider.authorization = "Bearer variant1-loopback-fixture"
    path.write_text(json.dumps(settings))
    return settings


def new_chat(ws, request):
    ws.send(json.dumps({"type": "chat:session:new", "request_id": request}))
    return frame(ws, "chat:session")["navigation"]["effective_id"]


@pytest.mark.parametrize("runtime", ["mlx", "vllm", "sglang", "openai_compatible"])
def test_unattached_local_runtime_never_inherits_a_cloud_route(tmp_path, provider, runtime):
    cfg = configure(tmp_path, provider, runtime)
    engine = ExternalOpenAIRuntime(runtime, cfg)
    router = SimpleNamespace(mode="local", inference_runtime_id=runtime, engine=engine,
                             model_name=engine.model, engine_ready=False)
    assert new_chat_default(router) == (
        {"mode": "local", "provider": "local", "model": "fixture-local"}, "configured",
    )
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            first = native_session(ws)
            snapshot = options(ws, first)
            assert snapshot["default_source"] == "configured"
            assert snapshot["current"] is None and snapshot["default"] is None
            submit(ws, first, "hold", "This message is for the local runtime only.")
            frame(ws, "chat:rejected", ticket_id="hold", session_id=first, error="model_selection_required")
            second = new_chat(ws, "another")
            assert second != first
            assert options(ws, second)["current"] is None
            assert not provider.calls
            ws.send(json.dumps({"type": "mode:set", "scope": "session", "id": second, "mode": "cloud",
                                "provider": "deepseek", "model": "deepseek-chat", "request_id": "choose"}))
            frame(ws, "session:settings:ack", session_id=second, request_id="choose", status="applied")
            submit(ws, second, "chosen", "Deliberate loopback request.")
            assert finish(ws, second, "chosen") == "Answer from deepseek-chat"
            assert len(provider.calls) == 1 and "local runtime only" not in json.dumps(provider.calls)
        host.shutdown()

    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            frame(ws, "hello")
            assert options(ws, first)["current"] is None
            assert options(ws, second)["current"]["provider"] == "deepseek"
            assert new_chat(ws, "another") == second
            third = new_chat(ws, "third")
            assert third not in (first, second)
            assert options(ws, third)["current"] is None
            assert len(provider.calls) == 1
        host.shutdown()


def llama_config(tmp_path, provider, local, inference=None):
    path = tmp_path / "config/llm_config.json"
    settings = json.loads(path.read_bytes())
    settings["mode"] = "local"
    settings["local"].update(local)
    settings["action_surface"]["support_matrix"].append({
        "profile": "trusted-local.v1", "provider": "local", "adapter": "llama_cpp.chat_completions",
        "model": "*.gguf", "status": "developer",
    })
    if inference is not None:
        settings["inference"] = inference
    with_deepseek(settings, provider)
    provider.authorization = "Bearer variant1-loopback-fixture"
    path.write_text(json.dumps(settings))


def check_private(ws, session, provider):
    snapshot = options(ws, session)
    submit(ws, session, "local-only", "This text belongs on my missing local model.")
    if snapshot["current"] is not None:
        finish(ws, session, "local-only")
    assert not provider.calls
    assert snapshot["default_source"] == "configured"
    assert snapshot["current"] is None and snapshot["default"] is None
    frame(ws, "chat:rejected", ticket_id="local-only", session_id=session, error="model_selection_required")


@pytest.mark.parametrize("local", [
    {"model": "gone.gguf"}, {"autostart": False}, {"mmproj": "gone-proj.gguf"},
    {"autostart": "false"}, {"model": None},
])
def test_missing_local_selection_never_sends_to_a_cloud_account(tmp_path, provider, local):
    llama_config(tmp_path, provider, local)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        first = native_session(ws)
        check_private(ws, first, provider)
        second = new_chat(ws, "second")
        assert options(ws, second)["current"] is None
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        frame(ws, "hello")
        assert options(ws, first)["current"] is None
        assert options(ws, new_chat(ws, "third"))["current"] is None
        assert not provider.calls


def test_model_lost_after_in_app_selection_does_not_restore_the_cloud_fallback(tmp_path, provider, simulator):
    llama_config(tmp_path, provider, {"binary": str(simulator.resolve()), "port": 0, "backend": "cpu"})
    model = tmp_path / "models/user/private.gguf"
    model.parent.mkdir(parents=True)
    model.write_bytes(b"fixture")
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        first = native_session(ws)
        assert options(ws, first)["default_source"] == "fallback"
        select(ws, first, str(model.resolve()), "local-selection", True)
        assert options(ws, first)["default"]["mode"] == "local"
        assert local(ws, "eject", "stop")["status"] == "ejected"
        model.unlink()
        check_private(ws, new_chat(ws, "after-loss"), provider)


@pytest.mark.parametrize("inference", [
    {"runtime": "llamacpp", "runtimes": {"llamacpp": {"model": "missing"}}},
    {"runtime": "llamacpp", "runtimes": None},
    {"runtime": "unrecognized"},
])
def test_unavailable_runtime_metadata_keeps_local_chats_private(tmp_path, provider, inference):
    llama_config(tmp_path, provider, {}, inference)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        check_private(ws, native_session(ws), provider)


def test_new_chat_rechecks_changed_settings_without_rerouting_an_existing_chat(tmp_path, provider):
    llama_config(tmp_path, provider, {})
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        first = native_session(ws)
        assert options(ws, first)["default_source"] == "fallback"
        llama_config(tmp_path, provider, {"model": "removed.gguf"})
        check_private(ws, new_chat(ws, "after-settings-change"), provider)
        assert options(ws, first)["current"]["model"] == "deepseek-chat"

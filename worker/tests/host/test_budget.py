"""Native chat routing and request limits with a loopback-only provider."""

import json
from types import SimpleNamespace

import pytest

from tests.host.test_host import (
    BINARY, automation_result, finish, frame, native_session, provider, running, submit,
)
from tests.models.test_local import configure, local, simulator


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")


def options(ws, sid):
    ws.send(json.dumps({"type": "model:options", "id": sid, "request_id": "choices"}))
    return frame(ws, "model:options", session_id=sid, request_id="choices")


def with_deepseek(settings, provider, limits=None):
    model = "deepseek-chat"
    settings["cloud"].update(provider="deepseek", deepseek_model=model, provider_options={
        "deepseek": {"synthetic_auth": True, "base_url": provider.origin + "/v1", "models": [model],
                     "context_windows": limits or {}},
    })
    settings["action_surface"]["support_matrix"].append({
        "profile": "trusted-local.v1", "provider": "deepseek", "adapter": "openai.*",
        "model": model, "status": "developer",
    })
    return {"mode": "cloud", "provider": "deepseek", "model": model}


def test_sampling_and_output_reserve_per_request_kind(tmp_path, provider):
    path = tmp_path / "config/llm_config.json"
    settings = json.loads(path.read_bytes())
    settings["sampling"].update(temperature=0.31, top_p=0.72, max_tokens=9)
    settings["cloud"]["custom_endpoints"][0]["context_length"] = 16384
    path.write_text(json.dumps(settings))
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            submit(ws, sid, "chat", "Summarize this.")
            assert finish(ws, sid, "chat") == "Answer from test-A"
            ws.send(json.dumps({"type": "automation:add", "name": "Budget", "prompt": "Brief report",
                                "trigger": {"type": "interval", "seconds": 3600},
                                "request_id": "add", "create_request_id": "create"}))
            task = frame(ws, "automation:accepted", action="add")["id"]
            ws.send(json.dumps({"type": "automation:run", "id": task, "request_id": "run"}))
            job = frame(ws, "automation:accepted", action="run")["job_id"]
            assert automation_result(ws, task, job)["status"] == "ok"
            assert [request["max_tokens"] for request in provider.calls] == [8192, 1024]
            for request in provider.calls:
                assert (request["temperature"], request["top_p"]) == (0.31, 0.72)
                assert request["tools"][0]["function"]["name"] == "ipython"
        host.shutdown()


def test_excess_input_settles_without_a_provider_attempt(tmp_path, provider):
    path = tmp_path / "config/llm_config.json"
    settings = json.loads(path.read_bytes())
    settings["cloud"]["context_windows"] = {"custom-fixture/test-A": 8192}
    path.write_text(json.dumps(settings))
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            submit(ws, sid, "oversize", "fixture-private " * 2000)
            start = frame(ws, "start", session_id=sid, ticket_id="oversize")
            done = frame(ws, "done", run_id=start["run_id"], status="error", durable=True)
            frame(ws, "run:settled", run_id=start["run_id"], status="error", durable=True)
            assert done["receipt"]["provider_attempts"] == 0
            assert "8192-token context window allows 3840 input tokens" in done["text"]
            assert "fixture-private" not in json.dumps(done)
            assert not provider.calls
        host.shutdown()


def test_tool_result_is_budgeted_before_the_next_provider_call(tmp_path, provider):
    path = tmp_path / "config/llm_config.json"
    settings = json.loads(path.read_bytes())
    settings["cloud"]["custom_endpoints"][0]["context_length"] = 8192
    path.write_text(json.dumps(settings))
    provider.tool = {"category": "build", "code": "print('large-response ' * 1400)"}
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            submit(ws, sid, "large", "Produce a large observation.")
            start = frame(ws, "start", session_id=sid, ticket_id="large")
            done = frame(ws, "done", run_id=start["run_id"], durable=True)
            frame(ws, "run:settled", run_id=start["run_id"], durable=True)
            assert done["status"] == "error"
            assert "8192-token context window allows 3840 input tokens" in done["text"]
            assert done["receipt"]["tool_results_by_status"] == {"ok": 1}
            assert done["receipt"]["provider_attempts"] == len(provider.calls) == 1
        host.shutdown()


def test_auto_local_context_uses_the_loaded_slot(tmp_path, simulator):
    directory, _, _ = configure(tmp_path, simulator)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)

        def limit():
            ws.send(json.dumps({"type": "chat:context", "id": sid, "request_id": "tokens"}))
            row = frame(ws, "chat:context", session_id=sid, request_id="tokens")
            assert row["model_configured"] is True
            return row["context_limit_tokens"]

        assert limit() is None
        assert not (directory / "starts").exists()
        submit(ws, sid, "load", "Read the actual local context.")
        assert finish(ws, sid, "load") == "local reply"
        status = local(ws, "get", "server")["runtime"]
        assert limit() == status["effective_context"] == 9216
        request = json.loads((directory / f"{status['pid']}.request").read_bytes())
        assert request["max_tokens"] == 4608
        assert local(ws, "eject", "eject")["status"] == "ejected"
        assert limit() is None


def test_first_chat_fallback_never_reroutes_existing_chats(tmp_path, provider):
    path = tmp_path / "config/llm_config.json"
    settings = json.loads(path.read_bytes())
    settings["mode"] = "local"
    settings["local"] = {}
    with_deepseek(settings, provider)
    path.write_text(json.dumps(settings))
    provider.authorization = "Bearer variant1-loopback-fixture"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            first = native_session(ws)
            choices = options(ws, first)
            assert choices["default_source"] == "fallback"
            assert choices["default"]["provider"] == choices["current"]["provider"] == "deepseek"
            assert choices["default"]["model"] == choices["current"]["model"] == "deepseek-chat"
            ws.send(json.dumps({"type": "mode:set", "scope": "session", "id": first, "mode": "cloud",
                                "provider": "custom-fixture", "model": "test-B", "request_id": "pin"}))
            frame(ws, "session:settings:ack", session_id=first, request_id="pin", status="applied")
            ws.send('{"type":"chat:session:new","request_id":"new"}')
            second = frame(ws, "chat:session")["navigation"]["effective_id"]
            assert second != first
            assert options(ws, second)["current"]["model"] == "deepseek-chat"
            assert not provider.calls
            submit(ws, second, "go", "Explicit request")
            assert finish(ws, second, "go") == "Answer from deepseek-chat"
            assert provider.auth_checks == [True]
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            frame(ws, "hello")
            assert options(ws, first)["current"]["model"] == "test-B"
            assert options(ws, second)["current"]["model"] == "deepseek-chat"
            assert json.loads(path.read_bytes())["mode"] == "local"
            assert len(provider.calls) == 1
        host.shutdown()

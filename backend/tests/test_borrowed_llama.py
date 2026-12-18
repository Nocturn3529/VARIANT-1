from contextlib import contextmanager
import json
from types import SimpleNamespace

import pytest

from llm_local_stream import call_local_inner
from model_runtime import openai_gateway
from model_runtime.benchmark import InferenceBenchmark
from model_runtime.context import LocalModelMismatch
from model_runtime.llama_server import LlamaServer
from tests.test_local_stream_restart import _Router
from tests.test_rust_host_local_attachment import Handler, Listener, PRIVATE


class Llama(Handler):
    def do_GET(self):
        self.record()
        if self.path == "/health":
            return self.respond(200, "application/json", b'{"status":"ok"}')
        assert self.path == "/props"
        server = self.server
        model = server.model
        if server.scenario == "wrong" or (server.scenario == "changed" and server.posts):
            model += ".other"
        if server.scenario in {"replaced", "closed"}:
            server.shutdown()
            server.server_close()
            server.replacement = Listener(server.server_port)
        body = json.dumps({"model_path": model}).encode()
        if server.scenario == "ambiguous":
            body = b'{"model_path":"other",' + body[1:]
        self.send_response(200)
        if server.scenario == "closed":
            self.send_header("Connection", "close")
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        self.record()
        self.server.posts.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
        if self.server.posts[-1].get("stream"):
            event = {"choices": [{"delta": {"content": "yes"}, "index": 0, "finish_reason": "stop"}]}
            return self.respond(200, "text/event-stream",
                                f"data: {json.dumps(event)}\n\ndata: [DONE]\n\n".encode())
        body = {
            "/v1/chat/completions": {"choices": [], "usage": {}},
            "/tokenize": {"tokens": [1, 2, 3]},
            "/v1/chat/completions/input_tokens": {"input_tokens": 3},
        }[self.path]
        self.respond(200, "application/json", json.dumps(body).encode())


@contextmanager
def fixture(tmp_path, scenario):
    with Listener() as listener:
        listener.RequestHandlerClass = Llama
        listener.model = str(tmp_path / "model Ω.gguf")
        listener.scenario = scenario
        listener.replacement = None
        engine = LlamaServer({"autostart": False, "port": listener.server_port,
                              "model": listener.model}, app_root=str(tmp_path))
        engine.ready = True
        try:
            yield listener, engine
        finally:
            if listener.replacement:
                listener.replacement.stop()


@pytest.mark.asyncio
@pytest.mark.parametrize("scenario", ["wrong", "closed", "replaced", "valid"])
@pytest.mark.parametrize("chat", [True, False])
async def test_counting_checks_exact_model_on_the_socket_receiving_text(tmp_path, scenario, chat):
    with fixture(tmp_path, scenario) as (listener, engine):
        if chat:
            count = await engine.count_prompt_tokens({"messages": [{"role": "user", "content": PRIVATE}]})
        else:
            count = await engine.count_tokens(PRIVATE)
        if scenario in {"wrong", "closed"}:
            assert not listener.posts
            assert count is None
        else:
            assert count == 3
            assert len(listener.sockets) == 1 and len(listener.posts) == 1
            assert PRIVATE in json.dumps(listener.posts)
        assert listener.requests[0][1] == "/props"
        if listener.replacement:
            listener.replacement.idle()


@pytest.mark.asyncio
@pytest.mark.parametrize("scenario", ["closed", "wrong", "replaced", "valid"])
async def test_local_stream_never_restarts_or_tries_another_model(tmp_path, scenario):
    with fixture(tmp_path, scenario) as (listener, engine):
        router = _Router()
        router.engine = engine
        router.model_name = listener.model
        result = call_local_inner(router, [{"role": "user", "content": PRIVATE}], {"max_tokens": 8})
        if scenario in {"closed", "wrong"}:
            with pytest.raises(LocalModelMismatch):
                await anext(result)
            assert not listener.posts
        else:
            assert [item async for item in result] == ["yes"]
            assert len(listener.posts) == 1
        assert len(listener.sockets) == 1 and not router.start_calls
        assert not listener.sent_credentials
        if listener.replacement:
            listener.replacement.idle()


@pytest.mark.asyncio
@pytest.mark.parametrize("scenario", ["closed", "wrong", "changed", "valid"])
async def test_local_benchmark_requires_the_same_server_and_model_for_each_round(tmp_path, scenario):
    async def broadcast(_):
        pass

    with fixture(tmp_path, scenario) as (listener, engine):
        manager = InferenceBenchmark(str(tmp_path), broadcast, lambda: {})
        manager.start(engine.base_url, listener.model, rounds=2, prompt=PRIVATE, engine=engine)
        await manager._task
        assert len(listener.sockets) == 1
        assert len(listener.posts) == {"valid": 2, "changed": 1}.get(scenario, 0)
        assert bool(manager.items) == (scenario == "valid")
        if listener.replacement:
            listener.replacement.idle()


@pytest.mark.asyncio
@pytest.mark.parametrize("operation", ["chat", "stream", "tokenize"])
@pytest.mark.parametrize("scenario", ["wrong", "ambiguous", "closed", "replaced", "valid"])
async def test_gateway_verifies_borrowed_model_before_forwarding(tmp_path, monkeypatch, scenario, operation):
    with fixture(tmp_path, scenario) as (listener, engine):
        async def ready(_):
            return engine

        async def body(_):
            if operation == "tokenize":
                return {"content": PRIVATE}
            return {"stream": operation == "stream", "messages": [{"role": "user", "content": PRIVATE}]}

        host = SimpleNamespace(router=SimpleNamespace(engine=engine, engine_ready=True, model_name="local"),
                               inference_observability=SimpleNamespace(record_request=lambda _: None))
        monkeypatch.setattr(openai_gateway, "_ensure_engine", ready)
        monkeypatch.setattr(openai_gateway, "_request_json", body)
        handle = openai_gateway.tokenize if operation == "tokenize" else openai_gateway.chat_completions
        if scenario in {"wrong", "closed", "ambiguous"}:
            with pytest.raises(openai_gateway.HTTPException) as error:
                await handle(host, None)
            assert error.value.status_code == 503
            assert not listener.posts
        else:
            result = await handle(host, None)
            assert result.status_code == 200
            if operation == "stream":
                assert b"yes" in b"".join([chunk async for chunk in result.body_iterator])
            assert len(listener.posts) == 1
        assert len(listener.sockets) == 1
        assert listener.requests[0][1] == "/props"
        if listener.replacement:
            listener.replacement.idle()

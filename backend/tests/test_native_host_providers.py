from __future__ import annotations

import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Event, Thread
from types import SimpleNamespace

import psutil
import pytest

from tests.test_rust_host import (
    BINARY, ROOT, check_source_worker, finish, frame, inventory, native_session, running, submit,
)


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
ROUTES = {
    "anthropic": ("claude-sonnet-4-6", "anthropic.messages"),
    "gemini": ("gemini-3-flash-preview", "gemini.generate_content"),
    "responses": ("fixture-responses", "openai.responses"),
}


def tool_frames(style, index, duplicate):
    code = (
        "import os\nvalues = ['α']\n" if index == 0 else "values.append('β')\n"
    ) + (
        "with open('effects', 'a', encoding='utf8') as f:\n"
        "    _ = f.write(values[-1])\n"
        "print(f'{os.getpid()}|{\"\".join(values)}')"
    )
    args = {"code": code}
    identity = "again" if duplicate else f"tool-{index}"
    if style == "responses":
        raw = json.dumps(args, ensure_ascii=False)
        item = {"id": f"fc_{index}", "call_id": identity, "type": "function_call", "name": "ipython"}
        completed = {**item, "arguments": raw, "status": "completed"}
        return [
            {"type": "response.output_item.added", "output_index": 0,
             "item": {**item, "status": "in_progress", "arguments": ""}},
            *[{"type": "response.function_call_arguments.delta", "output_index": 0,
               "item_id": item["id"], "delta": fragment} for fragment in (raw[:10], raw[10:])],
            {"type": "response.function_call_arguments.done", "output_index": 0,
             "item_id": item["id"], "arguments": raw},
            {"type": "response.output_item.done", "output_index": 0, "item": completed},
            {"type": "response.output_item.done", "output_index": 0, "item": completed},
        ], [{"type": "response.completed", "response": {"status": "completed", "output": [completed]}}]
    if style == "anthropic":
        raw = json.dumps(args, ensure_ascii=False)
        return [
            {"type": "content_block_start", "index": 0, "content_block": {
                "type": "tool_use", "name": "ipython", "id": identity, "input": {},
            }},
            *[{"type": "content_block_delta", "index": 0, "delta": {
                "type": "input_json_delta", "partial_json": fragment,
            }} for fragment in (raw[:20], raw[20:])],
            {"type": "content_block_stop", "index": 0},
        ], [{"type": "message_delta", "delta": {"stop_reason": "tool_use"}},
            {"type": "message_stop"}]
    call = {"name": "ipython", "args": args}
    if duplicate:
        call["id"] = identity
    part = {"functionCall": call, "thoughtSignature": f"signature-{index}"}
    return [
        {"candidates": [{"content": {"role": "model", "parts": [part]}}]},
    ], [{"candidates": [{"finishReason": "STOP"}]}]


def answer_frames(style):
    if style == "responses":
        return [
            {"type": "response.output_text.delta", "delta": "confirmed Ω"},
            {"type": "response.completed", "response": {
                "status": "completed", "usage": {"input_tokens": 321, "output_tokens": 2},
            }},
        ]
    if style == "anthropic":
        return [
            {"type": "message_start", "message": {"usage": {"input_tokens": 321}}},
            {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
            {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "confirmed Ω"}},
            {"type": "content_block_stop", "index": 0},
            {"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 2}},
            {"type": "message_stop"},
        ]
    return [
        {"candidates": [{"content": {"role": "model", "parts": [{"text": "confirmed Ω"}]},
                         "finishReason": "STOP"}]},
        {"usageMetadata": {"promptTokenCount": 321, "candidatesTokenCount": 2}},
    ]


@pytest.fixture(params=ROUTES)
def provider(request, tmp_path):
    style = request.param
    model, adapter = ROUTES[style]
    name = f"custom-{style}-test"
    state = SimpleNamespace(style=style, model=model, name=name, calls=[], hold=Event(),
                            release=Event(), behavior="normal")

    class Loopback(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def send_frames(self, frames):
            for item in frames:
                data = json.dumps(item, ensure_ascii=False)
                self.wfile.write(f"data: {data}\r\n\r\n".encode())
            self.wfile.flush()

        def do_POST(self):
            route = {
                "anthropic": "/v1/messages",
                "responses": "/v1/responses",
                "gemini": f"/v1beta/models/{model}:streamGenerateContent?alt=sse",
            }[style]
            if self.path != route or any(self.headers.get(key) for key in (
                "Authorization", "x-api-key", "x-goog-api-key",
            )):
                return self.send_error(400)
            payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            index = len(state.calls)
            state.calls.append(payload)
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            try:
                if state.behavior == "measured_gemini":
                    return self.send_frames(state.frames)
                if index >= 2:
                    return self.send_frames(answer_frames(style))
                opening, terminal = tool_frames(style, index, state.behavior == "duplicate")
                self.send_frames(opening)
                if state.behavior == "hold":
                    state.hold.set()
                    state.release.wait(12)
                elif state.behavior == "malformed":
                    self.wfile.write(b"data: {invalid}\n\n")
                elif state.behavior == "disconnect":
                    return
                elif state.behavior == "withdrawn":
                    terminal[0]["response"]["output"] = []
                self.send_frames(terminal)
            except OSError:
                pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Loopback)
    base = f"http://127.0.0.1:{server.server_port}"
    config = tmp_path / "config"
    config.mkdir()
    doc = json.loads((ROOT / "config/llm_config.default.json").read_bytes())
    doc["mode"] = "cloud"
    doc["cloud"].update(provider=name, model=model, custom_endpoints=[{
        "id": name, "name": name, "model": model, "models": [model],
        **({"api_style": "openai", "wire_transport": "responses"} if style == "responses"
           else {"api_style": style}),
        "base_url": base + ("/v1beta" if style == "gemini" else ""),
        "discover_models": False, "context_length": 32768,
    }])
    doc["action_surface"]["support_matrix"].append({
        "profile": "trusted-local.v1", "provider": name, "adapter": adapter,
        "model": model, "status": "developer",
    })
    (config / "llm_config.json").write_text(json.dumps(doc))
    thread = Thread(target=server.serve_forever, kwargs={"poll_interval": .05}, daemon=True)
    thread.start()
    try:
        yield state
    finally:
        state.release.set()
        server.shutdown()
        server.server_close()
        thread.join(2)


@pytest.mark.parametrize("provider", ["gemini"], indirect=True)
@pytest.mark.parametrize("reported", [None, 19, 21])
def test_gemini_charges_reasoning_once(tmp_path, provider, reported):
    from tests.test_rust_host_usage import cloud_path, query

    config = tmp_path / "config/llm_config.json"
    doc = json.loads(config.read_bytes())
    doc["cloud"]["pricing"] = {provider.model: {"input_per_million": 1.5, "output_per_million": 9}}
    config.write_text(json.dumps(doc), encoding="utf-8")
    provider.behavior = "measured_gemini"
    usage = {"promptTokenCount": 12, "candidatesTokenCount": 4, "thoughtsTokenCount": 3}
    if reported is not None:
        usage["totalTokenCount"] = reported
    provider.frames = [
        {"usageMetadata": {"promptTokenCount": 12, "thoughtsTokenCount": 1}},
        answer_frames("gemini")[0],
        {"usageMetadata": usage},
        {"usageMetadata": usage},
    ]
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "count", "single reply")
        run = frame(ws, "start", ticket_id="count")["run_id"]
        receipt = frame(ws, "done", run_id=run, durable=True, status="ok")["receipt"]
        frame(ws, "run:settled", run_id=run)
        raw = query(ws)["items"][0]["usage"]
        assert raw["output_tokens"] == 4 and raw["reasoning_tokens"] == 3
        assert raw["total_tokens"] == (reported or 16)
        assert receipt["prompt_tokens"] == 12 and receipt["completion_tokens"] == 7
        assert receipt["total_tokens"] == (reported or 19)
        assert not receipt["cost_known"]
        host.shutdown()
    assert len(provider.calls) == 1
    day, = json.loads(cloud_path(tmp_path).read_bytes())["days"].values()
    by_provider = day["providers"][provider.name]
    hour, = day["hours"].values()
    for row in (hour, by_provider, by_provider["models"][provider.model]):
        assert row["completion_tokens"] == 7 and row["reasoning_tokens"] == 3
        assert row["tokens" if row is hour else "total_tokens"] == (reported or 19)
        assert row["cost_usd"] == pytest.approx(0.000081)


def result(provider, index):
    payload = provider.calls[index + 1]
    if provider.style == "responses":
        assert payload["model"] == provider.model
        assert payload["tools"][0]["name"] == "ipython"
        call, reply = payload["input"][-2:]
        assert call["id"] == f"fc_{index}"
        assert call["call_id"] == reply["call_id"] == f"tool-{index}"
        assert reply["type"] == "function_call_output"
        return json.loads(reply["output"])
    if provider.style == "anthropic":
        assert payload["model"] == provider.model
        assert payload["tools"][0]["name"] == "ipython"
        call = payload["messages"][-2]["content"][0]
        result = payload["messages"][-1]["content"][0]
        assert call["id"] == result["tool_use_id"] == f"tool-{index}"
        return json.loads(result["content"])
    assert payload["tools"][0]["functionDeclarations"][0]["name"] == "ipython"
    part = payload["contents"][-2]["parts"][0]
    reply = payload["contents"][-1]["parts"][0]["functionResponse"]
    assert part["thoughtSignature"] == f"signature-{index}"
    assert part["functionCall"]["name"] == reply["name"] == "ipython"
    assert part["functionCall"]["id"] == reply["id"] == f"gemini_{index}"
    return json.loads(reply["response"]["result"])


def test_native_provider_multi_round_calls_reuse_only_one_worker(tmp_path, provider):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            ws.send(json.dumps({"type": "model:options", "id": sid, "request_id": "models"}))
            options = frame(ws, "model:options", request_id="models")
            selected = options["current"]
            assert selected["model"] == provider.model and selected["provider"] == provider.name
            offered = options["providers"][0]["models"][0]["reasoning_efforts"]
            if provider.style == "responses":
                assert not offered
                choices = [("xhigh", "rejected")]
            else:
                assert "low" in offered and "xhigh" not in offered
                choices = [("low", "applied"), ("xhigh", "rejected")]
            for effort, status in choices:
                ws.send(json.dumps({"type": "mode:set", "id": sid, "scope": "session", "mode": "cloud",
                                    "provider": provider.name, "model": provider.model,
                                    "reasoning_effort": effort, "request_id": effort}))
                frame(ws, "session:settings:ack", request_id=effort, status=status, session_id=sid)
            assert not provider.calls
            submit(ws, sid, "test", "two calls")
            assert finish(ws, sid, "test") == "confirmed Ω"
            assert len(provider.calls) == 3
            for request in provider.calls:
                if provider.style == "anthropic":
                    assert request["thinking"]["type"] == "adaptive"
                    assert request["output_config"]["effort"] == "low"
                elif provider.style == "gemini":
                    assert request["generationConfig"]["thinkingConfig"]["thinkingLevel"] == "low"
                else:
                    assert "reasoning" not in request and "messages" not in request
            worker, = inventory(ws)
            process = psutil.Process(worker["pid"])
            check_source_worker(host, process)
            for index, text in enumerate(("α", "αβ")):
                receipt = result(provider, index)
                assert receipt["status"] == "ok"
                assert receipt["text"].strip() == f"{worker['pid']}|{text}"
            assert (tmp_path / "effects").read_text(encoding="utf8") == "αβ"
            ws.send(json.dumps({"type": "chat:context", "id": sid, "request_id": "tokens"}))
            context = frame(ws, "chat:context", request_id="tokens")
            assert (context["used_tokens"], context["context_limit_tokens"]) == (321, 32768)
        host.shutdown()
        assert not process.is_running()
        assert "signature-" not in host.log.read_text(errors="replace")


@pytest.mark.parametrize("provider", ["responses"], indirect=True)
@pytest.mark.parametrize("transport", [None, "responses"])
def test_native_responses_alias_requires_consistent_final_output(tmp_path, provider, transport):
    path = tmp_path / "config" / "llm_config.json"
    config = json.loads(path.read_text())
    row = config["cloud"]["custom_endpoints"][0]
    row["api_style"] = "responses"
    if transport is None:
        row.pop("wire_transport")
    path.write_text(json.dumps(config))
    provider.behavior = "withdrawn"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            submit(ws, sid, "withdrawn", "do not run this")
            turn = frame(ws, "start", session_id=sid)
            frame(ws, "done", run_id=turn["run_id"], durable=True, status="error")
            frame(ws, "run:settled", run_id=turn["run_id"])
            assert len(provider.calls) == 1
            assert not (tmp_path / "effects").exists()
            assert not inventory(ws)
        host.shutdown()


@pytest.mark.parametrize("behavior", ["malformed", "disconnect", "hold", "duplicate"])
def test_native_provider_uncertain_or_duplicate_request_never_replays(tmp_path, provider, behavior):
    provider.behavior = behavior
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            submit(ws, sid, "interrupted", "run once")
            turn = frame(ws, "start", session_id=sid)
            if behavior == "hold":
                assert provider.hold.wait(5)
                with host.ws() as control:
                    frame(control, "hello")
                    control.send(json.dumps({"type": "cancel", "session_id": sid,
                                             "run_id": turn["run_id"], "admission_id": turn["admission_id"]}))
                    frame(control, "cancelling", accepted=True)
            done = frame(ws, "done", run_id=turn["run_id"], durable=True)
            assert done["status"] == ("cancelled" if behavior == "hold" else "error")
            frame(ws, "run:settled", run_id=turn["run_id"])
            provider.release.set()
            submit(ws, sid, "interrupted", "replay")
            frame(ws, "chat:rejected", ticket_id="interrupted")
            marker = tmp_path / "effects"
            if behavior == "duplicate":
                assert len(provider.calls) == 2
                assert marker.read_text(encoding="utf8") == "α"
            else:
                assert len(provider.calls) == 1
                assert not marker.exists()
                assert not inventory(ws)
        host.shutdown()


@pytest.fixture
def catalog(tmp_path):
    calls = []
    styles = {
        "/v1/chat/completions": ("chat", "authorization"),
        "/v1/responses": ("responses", "authorization"),
        "/v1/messages": ("anthropic", "x-api-key"),
        "/v1beta/models/gemini-3-flash-preview:streamGenerateContent?alt=sse": ("gemini", "x-goog-api-key"),
    }

    class LocalModels(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            if self.path not in styles:
                return self.send_error(404)
            style, key = styles[self.path]
            headers = {name: self.headers.get(name) for name in ("authorization", "x-api-key", "x-goog-api-key")
                       if name in self.headers}
            credential = "variant1-loopback-fixture"
            if key == "authorization":
                credential = f"Bearer {credential}"
            if headers != {key: credential}:
                return self.send_error(403)
            payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            calls.append((style, payload))
            if style == "chat":
                rows = [{"choices": [{"delta": {"content": "confirmed Ω"}, "finish_reason": "stop"}],
                         "usage": {"prompt_tokens": 321, "completion_tokens": 2}}]
            else:
                rows = answer_frames(style)
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            self.wfile.write("".join(f"data: {json.dumps(row)}\n\n" for row in rows).encode())

    server = ThreadingHTTPServer(("127.0.0.1", 0), LocalModels)
    base = f"http://127.0.0.1:{server.server_port}"
    options = {"base_url": base, "synthetic_auth": True, "api_key": "test-key-not-for-transport"}
    path = tmp_path / "config" / "llm_config.json"
    path.parent.mkdir()
    doc = json.loads((ROOT / "config/llm_config.default.json").read_bytes())
    doc["mode"] = "cloud"
    doc["cloud"].update(provider="opencode-go", model="glm-5.4", provider_options={
        "opencode-go": {**options, "models": ["glm-5.4", "longcat-2.5", "gpt-6-luna", "kimi-k3.1-pro"]},
        "anthropic": {**options, "models": ["claude-sonnet-4-6"]},
        "gemini": {**options, "base_url": base + "/v1beta", "models": ["gemini-3-flash-preview"]},
        "openai": {**options, "base_url": "https://not-loopback.invalid", "models": ["gpt-5.5"]},
        "xai": {"base_url": base, "models": ["grok-4.6"]},
    })
    doc["cloud"]["opencode-go_model"] = "kimi-k3.1-pro"
    doc["cloud"]["keys"] = {"opencode-go": "test-key-not-for-transport"}
    doc["action_surface"]["support_matrix"] = [{
        "profile": "trusted-local.v1", "provider": "*", "adapter": "*", "model": "*", "status": "developer",
    }]
    path.write_text(json.dumps(doc))
    thread = Thread(target=server.serve_forever, kwargs={"poll_interval": .05}, daemon=True)
    thread.start()
    try:
        yield calls
    finally:
        server.shutdown()
        server.server_close()
        thread.join(2)


def test_native_pinned_reasoning_command_and_context_meter(tmp_path, catalog):
    def meter(ws, sid):
        ws.send(json.dumps({"type": "chat:context", "request_id": "usage", "id": sid}))
        return frame(ws, "chat:context", session_id=sid, request_id="usage")

    def set_effort(ws, sid, value, status="applied", **extra):
        ws.send(json.dumps({"type": "reasoning:effort:set", "request_id": "level", "id": sid,
                            "effort": value, **extra}))
        return frame(ws, "session:settings:ack", operation="reasoning:effort:set",
                     session_id=sid, request_id="level", status=status)

    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            ws.send(json.dumps({"type": "mode:set", "id": sid, "mode": "cloud", "scope": "session",
                                "provider": "opencode-go", "model": "glm-5.4", "request_id": "pin"}))
            frame(ws, "session:settings:ack", request_id="pin", status="applied")
            empty = meter(ws, sid)
            assert empty["status"] == "empty" and empty["used_tokens"] == 0
            assert {"low", "max"} <= set(empty["reasoning_efforts"])
            assert empty["model"] == "glm-5.4" and empty["provider"] == "opencode-go"
            set_effort(ws, sid, "unknown", "rejected")
            set_effort(ws, sid, "max", "rejected", model="another")
            set_effort(ws, sid, "low", "rejected", session_id="other")
            set_effort(ws, sid, "low", "rejected", scope="default")
            chosen = set_effort(ws, sid, " Low ")
            assert chosen["route"]["reasoning_effort"] == "low"
            assert not catalog
            submit(ws, sid, "round", "check the pinned model")
            assert finish(ws, sid, "round") == "confirmed Ω"
            assert catalog[0][1]["reasoning_effort"] == "low"
            observed = meter(ws, sid)
            assert observed["used_tokens"] == 321 and observed["measurement"] == "provider_reported"
            assert sum(row["tokens"] for row in observed["categories"]) == 321
            assert observed["cached_input_tokens_reported"] is False
            assert observed["manifest_id"] and observed["captured_at"] > 0
            set_effort(ws, sid, "max")
            current = meter(ws, sid)
            assert current["manifest_id"] == observed["manifest_id"] and current["reasoning_effort"] == "max"
            ws.send('{"type":"chat:session:new","request_id":"new"}')
            other = frame(ws, "chat:session")["navigation"]["effective_id"]
            assert meter(ws, other)["model"] == "kimi-k3.1-pro"
            with host.ws(f"&view_role=detached_chat&view_chat_id={other}") as detached:
                frame(detached, "hello")
                detached.send(json.dumps({"type": "reasoning:effort:set", "request_id": "change",
                                          "id": sid, "effort": "low"}))
                frame(detached, "error", error="detached_chat_owner_mismatch")
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            frame(ws, "hello")
            snapshot = meter(ws, sid)
            assert snapshot["model"] == "glm-5.4" and snapshot["reasoning_effort"] == "max"
            assert snapshot["measurement"] == "estimated_projection"
            assert snapshot["used_tokens"] > 0 and snapshot["captured_at"] is None
            assert snapshot["manifest_id"] == "" and len(catalog) == 1
            submit(ws, sid, "again", "confirm")
            assert finish(ws, sid, "again") == "confirmed Ω"
            assert len(catalog) == 2 and catalog[1][1]["reasoning_effort"] == "max"


def test_native_builtin_model_options_and_selection_survive_restart(tmp_path, catalog):
    def options(ws, sid):
        ws.send(json.dumps({"type": "model:options", "request_id": "pick", "id": sid}))
        available = frame(ws, "model:options", request_id="pick", session_id=sid)
        assert all(marker not in json.dumps(available) for marker in (
            "test-key-not-for-transport", "variant1-loopback-fixture", "127.0.0.1", "not-loopback.invalid",
        ))
        return available

    def choose(ws, sid, request, name, model, expected="applied", **controls):
        count = len(catalog)
        ws.send(json.dumps({"type": "mode:set", "mode": "cloud", "scope": "session", "id": sid,
                            "request_id": request, "provider": name, "model": model, **controls}))
        ack = frame(ws, "session:settings:ack", session_id=sid, request_id=request, status=expected)
        assert len(catalog) == count
        return ack.get("route")

    def send(ws, sid, ticket, style):
        count = len(catalog)
        submit(ws, sid, ticket, "exercise model")
        assert finish(ws, sid, ticket) == "confirmed Ω"
        assert len(catalog) == count + 1
        actual, payload = catalog[-1]
        assert actual == style
        return payload

    go = "opencode-go"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            first = options(ws, sid)
            assert [p["id"] for p in first["providers"]] == [go, "anthropic", "gemini"]
            assert first["current"] == first["default"] == {
                "mode": "cloud", "provider": go, "model": "kimi-k3.1-pro", "reasoning_effort": "max",
            }
            assert not catalog
            assert send(ws, sid, "default", "chat")["reasoning_effort"] == "max"
            choose(ws, sid, "lower", go, "glm-5.4", reasoning_effort="low")
            assert send(ws, sid, "glm", "chat")["reasoning_effort"] == "low"
            choose(ws, sid, "messages", "anthropic", "claude-sonnet-4-6", reasoning_effort="off")
            assert send(ws, sid, "claude", "anthropic")["thinking"]["type"] == "disabled"
            choose(ws, sid, "alternate", go, "gpt-6-luna", reasoning_effort="xhigh")
            assert send(ws, sid, "gpt", "responses")["reasoning"]["effort"] == "xhigh"
            choose(ws, sid, "generate", "gemini", "gemini-3-flash-preview", reasoning_effort="minimal")
            assert send(ws, sid, "google", "gemini")["generationConfig"]["thinkingConfig"]["thinkingLevel"] == "minimal"
            assert options(ws, sid)["providers"][0]["id"] == "gemini"
            active = choose(ws, sid, "toggle", go, "longcat-2.5", reasoning_enabled=False)
            assert active["reasoning_enabled"] is False
            choose(ws, sid, "remote", "openai", "gpt-5.5", "rejected")
            choose(ws, sid, "missing", "xai", "grok-4.6", "rejected")
            choose(ws, sid, "unsupported", go, "longcat-2.5", "rejected", reasoning_effort="high")
            choose(ws, sid, "invalid", go, "longcat-2.5", "rejected", reasoning_enabled="false")
            assert options(ws, sid)["current"] == active
            assert send(ws, sid, "disabled", "chat")["thinking"]["type"] == "disabled"
        host.shutdown()

    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            assert options(ws, sid)["current"] == active
            assert send(ws, sid, "still-disabled", "chat")["thinking"]["type"] == "disabled"
            choose(ws, sid, "on", go, "longcat-2.5", reasoning_enabled=True)
            assert send(ws, sid, "enabled", "chat")["thinking"]["type"] == "enabled"
            ws.send('{"type":"chat:session:new","request_id":"new"}')
            new = frame(ws, "chat:session")["navigation"]["effective_id"]
            assert new != sid
            assert options(ws, new)["current"] == first["default"]
        host.shutdown()
        assert len(catalog) == 8
        for marker in ("test-key-not-for-transport", "variant1-loopback-fixture"):
            assert marker not in json.dumps(catalog)
            assert marker not in host.log.read_text(errors="replace")

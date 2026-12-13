from __future__ import annotations

import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Event, Thread
from types import SimpleNamespace

import psutil
import pytest

from tests.test_rust_host import (
    BINARY, ROOT, finish, frame, inventory, native_session, running, submit,
)


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
ROUTES = {
    "anthropic": ("claude-sonnet-4-6", "anthropic.messages"),
    "gemini": ("gemini-3-flash-preview", "gemini.generate_content"),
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
            route = ("/v1/messages" if style == "anthropic" else
                     f"/v1beta/models/{model}:streamGenerateContent?alt=sse")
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
        "id": name, "name": name, "api_style": style, "model": model, "models": [model],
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


def result(provider, index):
    payload = provider.calls[index + 1]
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
            assert "low" in offered and "xhigh" not in offered
            for effort, status in (("low", "applied"), ("xhigh", "rejected")):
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
                else:
                    assert request["generationConfig"]["thinkingConfig"]["thinkingLevel"] == "low"
            worker, = inventory(ws)
            process = psutil.Process(worker["pid"])
            assert process.ppid() == host.proc.pid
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

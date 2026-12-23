from __future__ import annotations

import asyncio
import json
from pathlib import Path

import httpx
import pytest

from assistant_turn import AssistantTurn, truncated_tool_outcomes, turn_disposition
import llm_cloud_stream as cloud
import llm_local_stream as local
from llm_stream_diagnostics import StreamDiagnostics, counting_tool_sink, sanitize_openai_stream_diagnostics
from model_runtime import native_openai as native
from model_runtime.openai_sse import OpenAIChatSSEDecoder
from session_catalog.service import IPYTHON_PROVIDER_SPEC
from tests.test_cloud_stream_reliability import _client_for, _router, _StreamResponse
from tests.test_local_stream_restart import _Router
from tool_calling import ToolCallAccumulator


@pytest.fixture
def library():
    binding = native.selected_stream_library()
    if binding is None:
        pytest.skip(f"set {native.SELECTOR} to the absolute host library path")
    return binding


def test_selector_pins_a_validated_library_and_rejects_relative_paths(monkeypatch, tmp_path):
    selected = native.selected_stream_library
    selected.cache_clear()
    try:
        with monkeypatch.context() as m:
            m.delenv(native.SELECTOR, raising=False)
            assert selected() is None
            m.setenv(native.SELECTOR, "relative-path")
            assert selected() is None
            selected.cache_clear()
            with pytest.raises(RuntimeError, match="absolute"):
                selected()
            for path in (tmp_path, tmp_path / "missing", Path(__file__)):
                m.setenv(native.SELECTOR, str(path.resolve()))
                with pytest.raises(RuntimeError, match=native.SELECTOR):
                    selected()
    finally:
        selected.cache_clear()


def _line(payload):
    return "data: " + json.dumps(payload, ensure_ascii=False, separators=(",", ":"))


def _choice(delta, finish=None):
    return _line({"choices": [{"delta": delta, "finish_reason": finish}]})


def _fragment(args, *, name="", index=0, identity="", replay=None):
    call = {"index": index, "function": {"arguments": args}}
    if identity:
        call["id"] = identity
    if name:
        call["function"]["name"] = name
    if replay:
        call["provider_replay"] = replay
    return _choice({"tool_calls": [call]})


class _ByteResponse(_StreamResponse):
    def __init__(self, rows, *, size=1, error=None):
        super().__init__(rows)
        self.size = size
        self.error = error
        self.starts = 0
        self.closed = 0

    async def aiter_bytes(self):
        self.starts += 1
        try:
            wire = "\r\n".join(self.lines).encode() + (b"\n" if self.error else b"")
            for offset in range(0, len(wire), self.size):
                yield wire[offset:offset + self.size]
            if self.error:
                raise self.error
        finally:
            self.closed += 1

    async def aiter_lines(self):
        raise AssertionError("native streams must read raw bytes")


def _open(monkeypatch, response, kind, accumulator, diagnostics, *, thinking=None, usage=None,
          reports=None):
    monkeypatch.setattr(httpx, "AsyncClient", _client_for(response))
    kwargs = {
        "reasoning_sink": thinking.append if thinking is not None else None,
        "tool_call_sink": counting_tool_sink(accumulator, diagnostics),
        "tools": [IPYTHON_PROVIDER_SPEC],
        "stream_diagnostics": diagnostics,
    }
    args = ([{"role": "user", "content": "fixture"}], {"max_tokens": 100})
    if kind == "local":
        router = _Router()
        router.engine.ready = True
        stream = local.call_local(router, *args, **kwargs)
    else:
        router = _router()
        if reports is not None:
            monkeypatch.setattr(router, "_patch_model_request_stream", lambda ref, data: reports.append(data))
        stream = cloud.call_openai(router, *args, "test-model-key", **kwargs)
    if usage is not None:
        monkeypatch.setattr(router, "_record_usage", lambda *args, **kw: usage.append(kw["raw_usage"]))
    return stream


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ["local", "cloud"])
async def test_native_openai_fragments_match_python_call_ids_and_counting(monkeypatch, library, kind):
    rows = [
        ": keepalive", "event: message", "",
        _choice({"thinking": "📝"}),
        _choice({"reasoning_content": "first", "reasoning": "ignored"}),
        _fragment('{"category":"test",', name="ip", index=1, identity="session-1"),
        _fragment({}, name="ipython", index=0, identity="session-0", replay={"challenge": "résumé"}),
        _choice({"content": "हेलो"}),
        _fragment('"code":"print(42)"}', name="ython", index=1),
        _fragment('{"category":"second","code":"print(1)"}', index=0),
        _choice({}, "tool_calls"),
        _line({"usage": {"prompt_tokens": 87, "completion_tokens": 17}, "choices": []}),
        "data: [DONE]",
    ]
    async def replay(response):
        sink, counts, thinking, usage, reports = ToolCallAccumulator(), StreamDiagnostics(), [], [], []
        stream = _open(monkeypatch, response, kind, sink, counts, thinking=thinking, usage=usage, reports=reports)
        assert await anext(stream) == "हेलो"
        if isinstance(response, _ByteResponse):
            assert sink.actions() == []
        assert [token async for token in stream] == []
        return sink.actions(), counts, thinking, usage, reports

    with monkeypatch.context() as m:
        m.setattr(native, "selected_stream_library", lambda: None)
        reference = await replay(_StreamResponse(rows))
    response = _ByteResponse(rows)
    observed = await replay(response)
    assert observed == reference
    calls, counts, thinking, usage, reports = observed
    assert [call["id"] for call in calls] == ["session-0", "session-1"]
    assert [call["tool"] for call in calls] == ["ipython", "ipython"]
    assert calls[1]["args"]["code"] == "print(42)"
    assert calls[0]["provider_replay"] == {"challenge": "résumé"}
    assert counts.tool_deltas == 4 and counts.finish_reason == "tool_calls"
    assert thinking == ["📝", "first"]
    assert usage == [{"prompt_tokens": 87, "completion_tokens": 17}]
    assert response.starts == response.closed == 1
    if kind == "cloud":
        assert reports[0] == sanitize_openai_stream_diagnostics(reports[0])
        assert reports[0]["terminal_kind"] == "done"


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ["local", "cloud"])
@pytest.mark.parametrize("fault", ["disconnect", "eof", "cancel", "aborted", "provider", "malformed", "late"])
async def test_native_openai_failed_or_ambiguous_attempt_never_releases_tools(
        monkeypatch, library, kind, fault):
    rows = [_fragment('{"category":"one","code":"print(1)"}', name="ipython", identity="unsafe")]
    exc = None
    if fault == "disconnect":
        exc = httpx.RemoteProtocolError("fixture")
    elif fault == "cancel":
        exc = asyncio.CancelledError()
    elif fault == "aborted":
        rows.append(_choice({}, "cancelled"))
    elif fault == "provider":
        rows += [_choice({}, "tool_calls"), _line({"error": {"message": "mock failure"}})]
    elif fault == "malformed":
        rows += ["data: {malformed", "data: [DONE]"]
    elif fault == "late":
        rows += [_choice({}, "tool_calls"), _fragment(" "), "data: [DONE]"]
    response = _ByteResponse(rows, size=4096, error=exc)
    sink, counts = ToolCallAccumulator(), StreamDiagnostics()
    stream = _open(monkeypatch, response, kind, sink, counts)
    if fault == "aborted":
        assert [token async for token in stream] == []
        assert turn_disposition(AssistantTurn(stop_reason=counts.finish_reason)) == "aborted"
    else:
        with pytest.raises(asyncio.CancelledError if fault == "cancel" else (local.LocalEngineError, ValueError)):
            _ = [token async for token in stream]
    assert counts.tool_deltas == 0 and sink.actions() == []
    assert response.starts == response.closed == 1


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ["local", "cloud"])
async def test_native_openai_close_before_done_discards_pending_calls(monkeypatch, library, kind):
    response = _ByteResponse([
        _fragment('{"category":"test","code":"print(42)"}', name="ipython"),
        _choice({"content": "already visible"}), _choice({}, "tool_calls"), "data: [DONE]",
    ], size=4096)
    sink, counts = ToolCallAccumulator(), StreamDiagnostics()
    stream = _open(monkeypatch, response, kind, sink, counts)
    assert await anext(stream) == "already visible"
    await stream.aclose()
    assert counts.tool_deltas == 0 and sink.actions() == []
    assert response.starts == response.closed == 1


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ["local", "cloud"])
async def test_native_openai_length_preserves_only_call_bound_failure(monkeypatch, library, kind):
    response = _ByteResponse([
        _fragment('{"category":"test","code":"print(42)"}', name="ipython", identity="cut-short"),
        _choice({}, "max-output-tokens"), _choice({}, "stop"), "data: [DONE]",
    ])
    sink, counts = ToolCallAccumulator(), StreamDiagnostics()
    stream = _open(monkeypatch, response, kind, sink, counts)
    assert [token async for token in stream] == []
    turn = AssistantTurn(tool_calls=tuple(sink.actions()), stop_reason=counts.finish_reason)
    assert turn_disposition(turn) == "truncated_tools"
    result = truncated_tool_outcomes(turn.actions)
    assert len(result) == 1 and result[0]["call_id"] == "cut-short" and not result[0]["executed"]


@pytest.mark.asyncio
@pytest.mark.parametrize("arguments", ['{"code":', '{"count":NaN}', '[1]', '{"code":1}{}'])
async def test_native_openai_partial_json_yields_non_executable_rejection(monkeypatch, library, arguments):
    response = _ByteResponse([_fragment(arguments, name="ipython", identity="invalid"), "data: [DONE]"])
    sink, counts = ToolCallAccumulator(), StreamDiagnostics()
    stream = _open(monkeypatch, response, "cloud", sink, counts)
    assert [token async for token in stream] == []
    assert len(sink.actions()) == 1 and sink.actions()[0]["argument_error"]


@pytest.mark.asyncio
async def test_native_openai_frame_bound_and_close_before_ignored_tail(library):
    decoder = OpenAIChatSSEDecoder(max_frame_chars=100)
    response = _ByteResponse([_choice({"content": "😀" * 30}), "data: [DONE]", "data: " + ("x" * 2048)],
                            size=131072)
    async with native.ChatStream(decoder, None, None) as stream:
        assert [delta["content"] async for _, delta in stream.events(response)] == ["😀" * 30]
    assert decoder.terminal_kind == "done" and decoder.malformed_events == 0
    assert stream.handle is None and response.closed == 1
    response = _ByteResponse(["data: " + "q" * 65537], size=131072)
    async with native.ChatStream(decoder, None, None) as stream:
        with pytest.raises(ValueError, match="bounded frame"):
            _ = [event async for event in stream.events(response)]
    assert decoder.end_reason == "oversized_event" and stream.handle is None


@pytest.mark.asyncio
async def test_complete_turn_cancel_after_tools_only_stream_drops_every_call():
    from llm_profiles import complete_turn
    from tests.test_llm_profiles import FakeRouter

    cancelled = asyncio.Event()

    class ToolsOnly(FakeRouter):
        async def stream(self, messages, **kwargs):
            async for text in super().stream(messages, **kwargs):
                yield text
            kwargs["stream_diagnostics"].note_finish_reason("tool_calls")
            cancelled.set()

    router = ToolsOnly(tokens=(), tool_deltas=[[{
        "index": 0, "id": "cancel-before-turn",
        "function": {"name": "ipython", "arguments": '{"category":"test","code":"print(42)"}'},
    }]])
    turn = await complete_turn(router, [], tools=[IPYTHON_PROVIDER_SPEC], should_stop=cancelled.is_set)
    assert turn_disposition(turn) == "aborted" and turn.actions == []


def test_native_ipython_spec_matches_canonical_openai_wire_tool():
    from tool_calling import to_openai_tools

    fixture = Path(__file__).resolve().parents[2] / "rust" / "host" / "src" / "models" / "ipython.json"
    assert json.loads(fixture.read_text(encoding="utf-8")) == to_openai_tools([IPYTHON_PROVIDER_SPEC])[0]


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ["cloud", "local"])
async def test_task_cancellation_while_waiting_for_trailer_releases_handle_and_no_calls(
        monkeypatch, library, kind):
    waiting = asyncio.Event()
    released = []

    class WaitingResponse(_ByteResponse):
        async def aiter_bytes(self):
            self.starts += 1
            try:
                yield ("\n".join(self.lines) + "\n").encode()
                waiting.set()
                await asyncio.Event().wait()
            finally:
                self.closed += 1

    response = WaitingResponse([
        _fragment('{"category":"build","code":"print(1)"}', name="ipython", identity="waiting"),
        _choice({}, "tool_calls"),
    ])
    free = library.variant1_model_stream_free

    def release(handle):
        released.append(handle)
        free(handle)

    monkeypatch.setattr(library, "variant1_model_stream_free", release)
    sink, counts = ToolCallAccumulator(), StreamDiagnostics()
    stream = _open(monkeypatch, response, kind, sink, counts)

    async def consume():
        return [part async for part in stream]

    task = asyncio.create_task(consume())
    await asyncio.wait_for(waiting.wait(), timeout=2)
    assert counts.finish_reason == "tool_calls" and counts.tool_deltas == 0
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    assert sink.actions() == [] and counts.tool_deltas == 0
    assert response.starts == response.closed == len(released) == 1

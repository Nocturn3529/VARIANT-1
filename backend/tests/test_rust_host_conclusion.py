"""Real native chat admission, CPython and a disposable local connector."""

import json
import sys

import pytest

from extensions.packages_v2 import create_extension_package_service
from tests.test_rust_host import BINARY, frame, native_session, provider, running, submit
from tests.test_rust_host_input import fence, queue
from tests.test_rust_host_mcp import SERVER
from tests.test_rust_host_usage import wire


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host executable")


@pytest.fixture
def effects(tmp_path):
    source = tmp_path / "connector"
    source.mkdir()
    command = [sys.executable, "-I", "-B", "-u", "server.py", str(tmp_path)]
    manifest = {
        "schema_version": 2, "id": "local.stdio-demo", "name": "Stdio plugin", "version": "1.0.0",
        "entrypoints": {"mcp_servers": [{"id": "echo-local", "transport": "stdio", "command": command}]},
    }
    (source / "variant1.plugin.json").write_text(json.dumps(manifest), encoding="utf-8")
    (source / "server.py").write_text(
        SERVER.replace("pathlib.Path(__file__).parent", "pathlib.Path(sys.argv[1])"), encoding="utf-8",
    )
    create_extension_package_service(str(tmp_path / "data")).install(str(source))
    return tmp_path / "effects"


def invoke(text, suffix=""):
    return {"category": "operate", "code": f"""
echo, = connectors.search(server_id="echo-local", kind="tool")["mcp"]
reply = echo.invoke(arguments={{"text":{text!r}}}, request_id={text!r}, conclude=True)
{suffix}
"""}


def settled(ws, start):
    done = frame(ws, "done", status="ok", durable=True, **fence(start))
    status = frame(ws, "run:settled", status="ok", **fence(start))
    assert done["receipt"]["terminal_reason"] == status["receipt"]["terminal_reason"]
    return done


def test_connector_conclusion_finishes_without_reissuing_effect_or_provider_call(tmp_path, provider, effects):
    provider.tool = invoke("done-Δ", 'print("unverified result")')
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            submit(ws, sid, "one", "invoke")
            start = frame(ws, "start", ticket_id="one")
            done = settled(ws, start)
            assert done["receipt"]["terminal_reason"] == "concluded_effect", done
            assert done["receipt"]["llm_calls"] == 1
            assert done["text"].startswith("[ipython] ") and "done-Δ" in done["text"]
            assert "unverified result" not in done["text"]
            assert json.loads(done["text"].removeprefix("[ipython] "))["ok"] is True
        host.shutdown()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        assert native_session(ws) == sid
        submit(ws, sid, "one", "invoke")
        prior = frame(ws, "chat:execution", ticket_id="one")["submission"]
        assert prior["status"] == "settled" and prior["run_id"] == start["run_id"]
        assert len(provider.calls) == 1
        assert effects.read_text(encoding="utf-8") == "done-Δ\n"


def test_pending_follow_up_prevents_early_completion(tmp_path, provider, effects):
    provider.tool = lambda user: invoke("first") if user == "hold" else None
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "one", "hold")
        start = frame(ws, "start", ticket_id="one")
        assert provider.hold.wait(3)
        try:
            queue(ws, sid, start, "continue", "follow_up")
        finally:
            provider.release.set()
        done = settled(ws, start)
        assert done["receipt"]["terminal_reason"] == "completed" and len(provider.calls) == 2
        assert done["text"] == "Answer from test-A"
        messages = provider.calls[-1]["messages"]
        assert [m["role"] for m in messages[-3:]] == ["tool", "assistant", "user"]
        assert "first" in messages[-2]["content"] and messages[-1]["content"] == "continue"
        assert effects.read_text(encoding="utf-8") == "first\n"


@pytest.mark.parametrize("last, model_text, expected", [
    ("conclude", "", "concluded_effect"),
    ("conclude", "Already answered", "concluded_effect"),
    ("ordinary", "", "completed"),
    ("failed", "", "completed"),
])
def test_all_cells_in_batch_must_conclude(tmp_path, wire, effects, last, model_text, expected):
    second = ({"code": "print('ordinary')"} if last == "ordinary" else
              invoke("two", "raise ValueError('after effect')" if last == "failed" else ""))

    class Script:
        def __iter__(self):
            if len(wire.requests) == 1:
                delta = {"role": "assistant", "content": model_text, "tool_calls": [
                    {"index": i, "type": "function", "id": f"cell-{i}",
                     "function": {"name": "ipython", "arguments": json.dumps(call)}}
                    for i, call in enumerate((invoke("one"), second))
                ]}
                reason = "tool_calls"
            else:
                delta = {"role": "assistant", "content": "Reviewed next"}
                reason = "stop"
            yield {"choices": [{"index": 0, "delta": delta, "finish_reason": None}]}
            yield {"choices": [{"index": 0, "delta": {}, "finish_reason": reason}]}
            yield {"choices": [], "usage": {"prompt_tokens": 20, "completion_tokens": 10}}

    wire.events = Script()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, sid, "batch", "test")
        done = settled(ws, frame(ws, "start", ticket_id="batch"))
        receipt = done["receipt"]
        assert receipt["terminal_reason"] == expected and receipt["tool_calls"] == 2, done
        assert receipt["llm_calls"] == len(wire.requests) == (1 if last == "conclude" else 2)
        if last != "conclude":
            assert done["text"] == "Reviewed next"
            assert [m["tool_call_id"] for m in wire.requests[-1]["messages"][-2:]] == ["cell-0", "cell-1"]
        elif model_text:
            assert done["text"] == model_text
        else:
            first, second = done["text"].split("\n\n")
            assert first.startswith("[ipython] ") and "one" in first
            assert second.startswith("[ipython] ") and "two" in second
        assert effects.read_text(encoding="utf-8").splitlines() == (["one"] if last == "ordinary" else ["one", "two"])

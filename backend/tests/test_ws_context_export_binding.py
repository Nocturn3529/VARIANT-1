from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest

import ws_context_browser


@pytest.fixture
def context_request(monkeypatch, tmp_path):
    handler = {}
    ws_context_browser.register(lambda event: lambda fn: handler.setdefault(event, fn))
    exporter = Mock(return_value={"receipt": "synthetic"})
    monkeypatch.setattr(ws_context_browser, "export_view", exporter)
    sessions = SimpleNamespace(has_session=Mock(return_value=True))
    runtime = SimpleNamespace(sessions=sessions, session_context=object())
    host = SimpleNamespace(require_runtime=lambda: runtime)
    session = SimpleNamespace(viewed_session_id="chat-a")
    destination = str(tmp_path / "frozen Δ.md")

    async def send(**changes):
        socket = SimpleNamespace(send_json=AsyncMock())
        message = {
            "type": "external-context:request", "request_id": "r1", "operation": "export",
            "chat_id": "chat-a", "child_id": "", "view_id": "v1",
            "path": destination, "format": "markdown", "overwrite": False,
            **changes,
        }
        await handler[message["type"]](host, socket, session, message)
        socket.send_json.assert_awaited_once()
        reply, = socket.send_json.await_args.args
        assert reply["type"] == "external-context:result"
        assert reply["request_id"] == "r1" and reply["operation"] == "export"
        assert reply["chat_id"] == "chat-a"
        return reply

    return send, exporter, runtime, destination


@pytest.mark.asyncio
@pytest.mark.parametrize("markers", [
    {"user_initiated": True}, {"user_initiated": False}, {"user_initiated": None},
    {"approved_path": None}, {"approved_path": ""},
    {"approved_path": "other", "user_initiated": True},
    {"user_initiated": True, "overwrite": True},
])
async def test_partial_or_mismatched_native_export_is_not_dispatched(context_request, markers):
    send, exporter, runtime, destination = context_request
    reply = await send(**markers)
    exporter.assert_not_called()
    runtime.sessions.has_session.assert_not_called()
    assert reply["ok"] is False and "result" not in reply
    assert reply["error"]["code"] == "context_request_invalid"
    assert destination not in reply["error"]["message"]


@pytest.mark.asyncio
async def test_complete_native_export_still_requires_native_owner(context_request):
    send, exporter, runtime, destination = context_request
    reply = await send(user_initiated=True, approved_path=destination)
    exporter.assert_not_called()
    runtime.sessions.has_session.assert_not_called()
    assert reply["ok"] is False and "result" not in reply
    assert "native" in reply["error"]["message"].lower()


@pytest.mark.asyncio
@pytest.mark.parametrize(("format_name", "overwrite"), [("markdown", False), ("jsonl", True)])
async def test_unmarked_desktop_export_keeps_explicit_choices(context_request, format_name, overwrite):
    send, exporter, runtime, destination = context_request
    reply = await send(format=format_name, overwrite=overwrite)
    exporter.assert_called_once()
    args, kwargs = exporter.call_args
    assert args == (runtime.session_context, "chat-a", "v1")
    assert kwargs["format"] == format_name and kwargs["path"] == destination
    assert kwargs["overwrite"] is overwrite and not kwargs["cancelled"]()
    assert reply["ok"] is True and reply["result"] == {"receipt": "synthetic"}

from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock, call

import pytest

import ws_chat_sessions


DELETE = "chat:session:delete"


@pytest.fixture
def legacy():
    handlers = {}

    def on(*names):
        def register(fn):
            handlers.update(dict.fromkeys(names, fn))
            return fn
        return register

    ws_chat_sessions.register(on)
    assert not handlers.keys() & {"chat:delete:review", "chat:delete:confirm"}
    server = Mock()
    server.hub.broadcast = AsyncMock()
    installed = server.require_runtime.return_value
    installed.sessions.has_session.return_value = True
    installed.sessions.get_session.return_value = None
    installed.session_runtimes.tombstone_chat_owner = AsyncMock(return_value="fallback")
    return handlers[DELETE], server, AsyncMock(), SimpleNamespace(viewed_session_id="target")


@pytest.mark.asyncio
@pytest.mark.parametrize("fields", [
    {"review_id": None}, {"approved": False}, {"review": {}}, {"confirmed": True},
    {"affected": []}, {"scope": ""}, {"expected_revision": 0}, {"expected_other": None},
    {"review_id": "private", "approved": False}, {"review_id": "private", "approved": True},
])
async def test_marked_delete_is_refused_before_accessing_any_session(legacy, fields):
    handler, server, socket, session = legacy
    await handler(server, socket, session, {"type": DELETE, "id": "target", "request_id": "request", **fields})
    server.require_runtime.assert_not_called()
    server.require_runtime.return_value.session_runtimes.tombstone_chat_owner.assert_not_called()
    server.hub.broadcast.assert_not_called()
    assert session.viewed_session_id == "target"
    socket.send_json.assert_awaited_once_with({
        "type": "chat:session:error", "operation": DELETE, "session_id": "target",
        "request_id": "request", "error": "Could not delete this conversation. Refresh the chat list.",
    })


@pytest.mark.asyncio
@pytest.mark.parametrize("viewed", ["target", "other"])
@pytest.mark.parametrize("correlation", [{"request_id": "electron"}, {}])
async def test_plain_delete_still_dispatches_once_and_preserves_viewer_rules(legacy, viewed, correlation):
    handler, server, socket, session = legacy
    session.viewed_session_id = viewed
    installed = server.require_runtime.return_value
    installed.chat.viewed_session_id.side_effect = lambda view: view.viewed_session_id
    await handler(server, socket, session, {"type": DELETE, "id": "target", **correlation})
    runtimes = installed.session_runtimes
    runtimes.tombstone_chat_owner.assert_awaited_once_with("target", installed.sessions)
    if viewed == "target":
        assert session.viewed_session_id == "fallback"
        runtimes.attach.assert_called_once_with("fallback", "", session, socket)
    else:
        assert session.viewed_session_id == "other"
        runtimes.attach.assert_not_called()
    deleted = {"type": "chat:session:deleted", "id": "target", "session_id": "target"}
    assert server.hub.broadcast.await_args_list == [call(deleted), call(installed.chat.sessions_message.return_value)]
    receipts = [call({**deleted, **correlation})] if correlation else []
    assert socket.send_json.await_args_list == [*receipts, call({"type": "chat:session", "session": None})]

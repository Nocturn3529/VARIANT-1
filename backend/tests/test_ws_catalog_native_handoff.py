from contextlib import closing
import json
import sqlite3
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from chat_session import ConnectionSession
from test_catalog_native_handoff import CHAT, NONCE, activate_fixture, clear, native_path
from test_session_catalog import catalog_stack  # noqa: F401
from tests.support.websocket import receive_until
from ws_dispatch import HANDLERS


GET = {"type": "chat:runtime:get", "request_id": "review"}
ACTION = {
    "type": "chat:runtime:action", "request_id": "recover",
    "action": "recover_native_handoff", "confirm": True,
}
DONE = "chat:runtime:action:done"
REJECTED = "chat:runtime:action:rejected"


def test_authenticated_main_view_recovers_only_the_reviewed_chat_once(server):
    pytest.importorskip("httpx")
    from starlette.testclient import TestClient
    from starlette.websockets import WebSocketDisconnect

    installed = server.APP.require_runtime()
    catalog, runtimes = installed.catalog, installed.session_runtimes
    sid = installed.sessions.create_session()
    catalog.select(sid, "build")
    prior = runtimes.runtime(sid)
    expected = clear(catalog, prior)
    action = {**ACTION, "id": sid, **expected}
    other = installed.sessions.create_session()
    client = TestClient(server.app)
    with pytest.raises(WebSocketDisconnect) as denied:
        with client.websocket_connect("/ws?token=invalid"):
            pytest.fail("unauthenticated WebSocket connected")
    assert denied.value.code == 1008
    url = f"/ws?token={server.AUTH_TOKEN}"
    for endpoint in (url, f"{url}&view_role=detached_chat&view_chat_id={sid}"):
        with client.websocket_connect(endpoint) as ws:
            ws.send_json({**GET, "id": sid})
            frame = receive_until(ws, "chat:runtime")
            assert frame["runtime"]["native_handoff_required"] is True
            assert "native_handoff" not in frame["runtime"] and NONCE not in json.dumps(frame)
            ws.send_json(action)
            rejection = receive_until(ws, REJECTED, forbidden=[DONE])
            assert rejection["request_id"] == "recover" and rejection["error"] == "handoff_unavailable"
            assert NONCE not in json.dumps(rejection)
    assert runtimes.runtime(sid) == prior
    installed.sessions.set_active(sid)
    unrelated = runtimes.runtime(other)
    with client.websocket_connect(url) as ws:
        ws.send_json({**GET, "id": sid})
        frame = receive_until(ws, "chat:runtime")
        review = frame["runtime"]["native_handoff"]
        assert frame["id"] == sid and frame["request_id"] == "review"
        assert review == {
            "required": True, "recoverable": True, "reason": "", "clear_nonce": NONCE,
            "runtime_version": prior.version, "catalog_release_id": prior.identity.catalog_release_id,
        }
        ws.send_json({"type": "chat:session:get", "id": sid})
        assert NONCE not in json.dumps(receive_until(ws, "chat:session"))
        assert runtimes.runtime(sid) == prior
        ws.send_json(action)
        done = receive_until(ws, DONE, forbidden=[REJECTED])
        assert done == {
            "type": DONE, "action": ACTION["action"], "id": sid, "request_id": "recover",
            "outcome": {
                "native_clear_acknowledged": True, "mutation_state_discarded": True,
                "catalog_release_id": catalog.current_release_id,
                "mount_revision": prior.identity.mount_revision + 1,
                "kernel_generation": prior.kernel_generation + 1,
            },
        }
        post = runtimes.runtime(sid)
        assert not post.mutation_write_enabled and not post.identity.selected_category_id
        ws.send_json(action)
        assert receive_until(ws, REJECTED, forbidden=[DONE])["error"] == "handoff_unavailable"
        assert runtimes.runtime(sid) == post
        ws.send_json({**GET, "id": sid})
        restored = receive_until(ws, "chat:runtime")["runtime"]
        assert "native_handoff" not in restored and "native_handoff_required" not in restored
    assert runtimes.runtime(other) == unrelated


@pytest.fixture
def mounted(catalog_stack):
    _, _, runtimes, _, _, catalog, kernel = catalog_stack
    catalog.select(CHAT, "build")
    activate_fixture(catalog, CHAT)
    session = ConnectionSession()
    socket = SimpleNamespace(send_json=AsyncMock())
    runtimes.attach(CHAT, session.attachment_id, session, socket)
    installed = SimpleNamespace(
        sessions=SimpleNamespace(has_session=lambda sid: sid == CHAT),
        session_runtimes=runtimes, kernel=kernel, catalog=catalog,
    )
    server = SimpleNamespace(require_runtime=lambda: installed, hub=SimpleNamespace(active=[socket]))
    prior = runtimes.runtime(CHAT)
    action = {**ACTION, "id": CHAT, **clear(catalog, prior)}

    async def call(msg):
        socket.send_json.reset_mock()
        await HANDLERS[msg["type"]](server, socket, session, msg)
        socket.send_json.assert_awaited_once()
        return socket.send_json.await_args.args[0]

    return server, session, socket, installed, prior, action, call


@pytest.mark.asyncio
async def test_requires_live_transport_exact_witness_and_boolean_confirmation(mounted, monkeypatch):
    server, session, socket, installed, prior, action, call = mounted
    attempt = AsyncMock(side_effect=AssertionError("unexpected rebase"))
    monkeypatch.setattr(installed.catalog, "structural_rebase", attempt)
    for change in (
        {"request_id": ""}, {"request_id": "x" * 201}, {"id": None}, {"id": "other"},
        {"confirm": False}, {"confirm": 1}, {"expected_release_id": None}, {"target_release_id": "other"},
        {"expected_native_clear_nonce": ""}, {"expected_native_clear_nonce": "af" * 16},
        {"expected_release_id": "stale"}, {"expected_runtime_version": True},
        {"expected_runtime_version": float(prior.version)}, {"expected_runtime_version": prior.version + 1},
    ):
        reply = await call({**action, **change})
        assert reply["type"] == REJECTED and NONCE not in json.dumps(reply)
    for key in ("confirm", "id", "request_id", "expected_native_clear_nonce",
                "expected_release_id", "expected_runtime_version"):
        assert (await call({k: v for k, v in action.items() if k != key}))["type"] == REJECTED
    server.hub.active.clear()
    assert "native_handoff" not in (await call({**GET, "id": CHAT}))["runtime"]
    assert (await call(action))["type"] == REJECTED
    server.hub.active.append(socket)
    installed.session_runtimes.detach(session.attachment_id)
    assert "native_handoff" not in (await call({**GET, "id": CHAT}))["runtime"]
    assert (await call(action))["type"] == REJECTED
    attempt.assert_not_awaited()
    assert installed.session_runtimes.runtime(CHAT) == prior


@pytest.mark.asyncio
async def test_review_and_action_independently_fence_live_or_uncertain_state(mounted, monkeypatch):
    _, _, _, installed, prior, action, call = mounted
    runtimes = installed.session_runtimes
    catalog = installed.catalog
    get = {**GET, "id": CHAT}
    assert (await call(get))["runtime"]["native_handoff"]["recoverable"]

    async def blocked(reason):
        review = (await call(get))["runtime"]["native_handoff"]
        assert review == {"required": True, "recoverable": False, "reason": reason}
        reply = await call(action)
        assert reply["type"] == REJECTED and reply["error"] == reason
        assert NONCE not in json.dumps(reply)
        assert runtimes.runtime(CHAT) == prior

    admission = runtimes.try_reserve_run(CHAT)
    try:
        await blocked("runtime_busy")
    finally:
        runtimes.finish_run(admission, status="cancelled")
    with runtimes.change_settings(CHAT):
        await blocked("runtime_busy")
    lease = SimpleNamespace(state="idle")
    runtimes.install_kernel_lease(CHAT, lease)
    try:
        await blocked("kernel_open")
    finally:
        runtimes.remove_kernel_lease(CHAT, lease)
    with monkeypatch.context() as patch:
        patch.setattr(installed.kernel, "status", lambda _: {"state": "starting", "pid": None})
        await blocked("kernel_open")
    clear(catalog, prior, "77" * 16)
    reply = await call(action)
    assert reply["type"] == REJECTED and reply["error"] == "witness_mismatch"
    with closing(sqlite3.connect(native_path(catalog))) as db, db:
        db.execute("UPDATE catalog_peer SET stamp=? WHERE chat_id=?", ("33" * 32, CHAT))
    await blocked("witness_mismatch")
    with closing(sqlite3.connect(native_path(catalog))) as db, db:
        db.execute("UPDATE catalog_peer SET stamp='damaged' WHERE chat_id=?", (CHAT,))
    await blocked("unavailable")


@pytest.mark.asyncio
@pytest.mark.parametrize("failure", ["observer", "delivery"])
async def test_uncertain_commit_never_retries_or_leaks_details(mounted, monkeypatch, failure):
    _, _, socket, installed, prior, action, call = mounted
    catalog = installed.catalog
    rebase = catalog.structural_rebase

    async def apply(*args, **kwargs):
        result = await rebase(*args, **kwargs)
        if failure == "observer":
            raise RuntimeError("private failure detail")
        return result

    attempt = AsyncMock(side_effect=apply)
    monkeypatch.setattr(catalog, "structural_rebase", attempt)
    if failure == "delivery":
        socket.send_json.side_effect = ConnectionError("disconnected")
        with pytest.raises(ConnectionError):
            await call(action)
        socket.send_json.assert_awaited_once()
        socket.send_json.side_effect = None
    else:
        reply = await call(action)
        assert reply["type"] == REJECTED and reply["error"] == "handoff_unconfirmed"
        assert "private" not in json.dumps(reply)
    after = installed.session_runtimes.runtime(CHAT)
    assert after.kernel_generation == prior.kernel_generation + 1
    assert not catalog.mutation.status(CHAT)["active"]
    assert "native_handoff" not in (await call({**GET, "id": CHAT}))["runtime"]
    assert (await call(action))["type"] == REJECTED
    attempt.assert_awaited_once()

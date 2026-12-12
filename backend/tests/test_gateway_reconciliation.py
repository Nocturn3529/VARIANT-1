"""Restart, redelivery and configuration recovery with local durable stores."""

import asyncio
import builtins
import json
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest

from durable_document import DocumentLoadError
from host_gateway import gateway_route
from messaging_gateway import MessagingGateway
from test_messaging_gateway import FakeAdapter, _envelope


def _gateway(path, runtime):
    gateway = MessagingGateway(str(path))
    gateway.register(FakeAdapter(gateway))
    host = SimpleNamespace(gateway=gateway, require_runtime=lambda: runtime)
    gateway.set_router(lambda envelope, text: gateway_route(host, envelope, text))
    return gateway


def _runtime():
    return SimpleNamespace(
        sessions=SimpleNamespace(
            has_session=Mock(return_value=True),
            create_session=Mock(return_value="original"),
            has_message_ticket=Mock(return_value=False),
            reply_for_message_ticket=Mock(return_value=""),
        ),
        chat=SimpleNamespace(run_task=AsyncMock()),
    )


def _configured(path, runtime):
    gateway = _gateway(path, runtime)
    gateway.update(enabled=True)
    gateway.update(adapter="fake", values={"enabled": True, "allowed_users": ["7"]})
    gateway.bind_session(_envelope().route_key, "original")
    return gateway


@pytest.mark.parametrize("restart", [False, True])
async def test_unproven_dispatch_only_looks_up_the_original_ticket(tmp_path, restart):
    path = tmp_path / "gateway.json"
    runtime = _runtime()
    gateway = _configured(path, runtime)
    envelope = _envelope(message_id="interrupted")
    runtime.chat.run_task.side_effect = asyncio.CancelledError()
    with pytest.raises(asyncio.CancelledError):
        await gateway.receive(envelope)
    assert gateway.ingress.admit(envelope, "hello").status == "routing"
    if restart:
        gateway = _gateway(path, runtime)
        await gateway.reconcile()
        assert gateway.ingress.admit(envelope, "hello").needs_reconciliation
        await gateway._pump_ingress_once()
        await asyncio.gather(*gateway._inflight)
        assert gateway.ingress.admit(envelope, "hello").status == "unknown"
        gateway = _gateway(path, runtime)
    for _ in range(2):
        assert not await gateway.receive(envelope)
        assert gateway.ingress.admit(envelope, "hello").status == "unknown"
    runtime.sessions.has_message_ticket.return_value = True
    assert not await gateway.receive(envelope)  # user ticket alone is insufficient
    runtime.sessions.reply_for_message_ticket.return_value = "durable reply"
    assert await gateway.receive(envelope)
    assert await gateway.receive(envelope)
    assert gateway.adapters["fake"].sent == [("9", "durable reply")]
    runtime.sessions.reply_for_message_ticket.assert_called_with("original", envelope.ticket_id)
    runtime.chat.run_task.assert_awaited_once()
    assert gateway.ingress.admit(envelope, "hello").attempts == 1


async def test_missing_binding_cannot_create_a_second_session_during_recovery(tmp_path):
    runtime = _runtime()
    gateway = _configured(tmp_path / "gateway.json", runtime)
    envelope = _envelope()
    gateway.ingress.admit(envelope, "hello")
    gateway.ingress.mark_routing(envelope)
    runtime.sessions.has_session.return_value = False
    assert not await gateway.receive(envelope)
    runtime.sessions.create_session.assert_not_called()
    runtime.chat.run_task.assert_not_awaited()
    assert gateway.ingress.awaiting_reconciliation(envelope)


async def test_only_failures_before_dispatch_are_retried(tmp_path, monkeypatch):
    runtime = _runtime()
    gateway = _configured(tmp_path / "gateway.json", runtime)
    envelope = _envelope()
    with monkeypatch.context() as patch:
        patch.setattr("chat_attachments.parse_chat_attachments", Mock(side_effect=OSError("busy")))
        assert not await gateway.receive(envelope)
    assert gateway.ingress.admit(envelope, "hello").status == "admitted"
    runtime.chat.run_task.assert_not_awaited()
    runtime.chat.run_task.side_effect = OSError("interrupted after dispatch")
    assert not await gateway.receive(envelope)
    assert not await gateway.receive(envelope)
    assert gateway.ingress.admit(envelope, "hello").status == "unknown"
    runtime.chat.run_task.assert_awaited_once()


async def test_dispatch_without_a_final_reply_is_reconciled(tmp_path):
    runtime = _runtime()
    gateway = _configured(tmp_path / "gateway.json", runtime)
    envelope = _envelope()
    assert not await gateway.receive(envelope)
    assert not await gateway.receive(envelope)
    assert gateway.ingress.awaiting_reconciliation(envelope)
    runtime.chat.run_task.assert_awaited_once()


def test_atomic_claim_excludes_another_receiver(tmp_path):
    path = tmp_path / "gateway.json"
    runtime = _runtime()
    first = _configured(path, runtime)
    second = _gateway(path, runtime)
    envelope = _envelope()
    first.ingress.admit(envelope, "hello")
    first.ingress.mark_routing(envelope)
    assert second.ingress.mark_routing(envelope).duplicate
    assert second.ingress.admit(envelope, "hello").attempts == 1


def test_unreadable_config_blocks_writes_until_successful_reload(tmp_path, monkeypatch):
    path = tmp_path / "gateway.json"
    original = _configured(path, _runtime())
    original.config["pairing"]["approved"].append({"platform": "fake", "user_id": "8"})
    original.save()
    before = path.read_bytes()
    real_open = builtins.open

    def fail_read(file, mode="r", *args, **kwargs):
        if file == str(path) and mode == "r":
            raise OSError("transient read failure")
        return real_open(file, mode, *args, **kwargs)

    with monkeypatch.context() as patch:
        patch.setattr(builtins, "open", fail_read)
        gateway = MessagingGateway(str(path))
        assert not gateway.config["enabled"] and gateway.public_state()["config_error"]
        with pytest.raises(DocumentLoadError):
            gateway.reload_config()
    with pytest.raises(DocumentLoadError):
        gateway.update(enabled=True)
    with pytest.raises(DocumentLoadError):
        gateway.bind_session("fake:9", "replacement")
    assert path.read_bytes() == before
    gateway.reload_config()
    gateway.update(enabled=False)
    recovered = json.loads(path.read_text(encoding="utf-8"))
    assert recovered == {**original.config, "enabled": False}
    assert not gateway.public_state()["config_error"]


@pytest.mark.parametrize("malformed", [
    b"{", b'{"sessions":[]}', b'{"pairing":{"pending":4}}', b'{"enabled":"false"}',
])
def test_bad_gateway_document_is_preserved_before_starting_fresh(tmp_path, malformed):
    path = tmp_path / "gateway.json"
    path.write_bytes(malformed)
    gateway = MessagingGateway(str(path))
    assert not gateway.config["enabled"]
    gateway.update(enabled=True)
    backup, = tmp_path.glob("gateway.json.invalid-*")
    assert backup.read_bytes() == malformed
    assert json.loads(path.read_text(encoding="utf-8"))["enabled"]

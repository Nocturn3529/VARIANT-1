import json
from dataclasses import replace

import pytest

from messaging_gateway.base import MessageEnvelope
from messaging_gateway.gateway import MessagingGateway


def _sender():
    return MessageEnvelope("telegram", "m1", "room", "7", "! hello")


def _row(request, user, platform="telegram"):
    return {"platform": platform, "request_id": request, "user_id": user}


def _gateway(path, pending, approved=()):
    path.write_text(json.dumps({"pairing": {"pending": pending, "approved": approved}}))
    return MessagingGateway(str(path))


def test_deny_consumes_one_request_and_cannot_approve_a_replacement(tmp_path):
    path = tmp_path / "messaging.json"
    gateway = MessagingGateway(str(path))
    sender = _sender()
    gateway._record_pairing_request(sender)
    gateway._record_pairing_request(sender)
    request, = gateway.pairing_state()["pending"]
    previous = request["request_id"]
    stale = MessagingGateway(str(path))
    assert not gateway.deny_pairing("discord", previous)
    assert not gateway.deny_pairing("telegram", previous, user_id="77")
    assert gateway.deny_pairing("telegram", previous, user_id=7)
    assert not gateway.deny_pairing("telegram", previous)
    assert not stale.approve_pairing("telegram", previous)
    assert stale.pairing_state() == {"pending": [], "approved": []}
    assert not stale.authorized(sender)[0]
    gateway._record_pairing_request(sender)
    current, = gateway.pairing_state()["pending"]
    assert current["request_id"] != previous
    assert not stale.approve_pairing("telegram", previous)
    assert not stale.approve_pairing("telegram", current["request_id"], user_id="8")
    assert gateway.approve_pairing("telegram", current["request_id"])
    assert not stale.deny_pairing("telegram", current["request_id"])
    assert gateway.authorized(sender)[0]
    gateway.update(adapter="telegram", values={"prefix": "!"})
    wrong_prefix = replace(sender, text="hello")
    assert not gateway.authorized(wrong_prefix)[0]
    gateway._record_pairing_request(wrong_prefix)
    assert gateway.pairing_state()["pending"] == []


def test_revoke_retires_all_stale_ids_but_only_for_the_exact_platform(tmp_path):
    path = tmp_path / "messaging.json"
    unrelated = [_row("shared", "7", "discord"), _row("other", "99")]
    pending = [_row("old", "7"), _row("shared", 7), _row("shared", "8"), *unrelated]
    keep = {"platform": "discord", "user_id": "7"}
    gateway = _gateway(path, pending, [{"platform": "telegram", "user_id": 7}, keep])
    assert not gateway.approve_pairing("telegram", "old")
    assert not gateway.revoke_pairing("telegram", " ")
    assert not gateway.revoke_pairing("telegram", "99")
    assert gateway.revoke_pairing("telegram", "7")
    reopened = MessagingGateway(str(path))
    assert reopened.pairing_state() == {"pending": unrelated, "approved": [keep]}
    assert not reopened.authorized(_sender())[0]
    assert not reopened.approve_pairing("telegram", "old")
    assert not reopened.approve_pairing("telegram", "shared")
    assert not reopened.revoke_pairing("telegram", "7")
    assert not reopened.approve_pairing("discord", "shared")
    assert reopened.deny_pairing("discord", "shared")
    assert reopened.pairing_state()["approved"] == [keep]
    reopened._record_pairing_request(_sender())
    current = reopened.pairing_state()["pending"][-1]
    assert current["request_id"] not in {"old", "shared"}
    assert reopened.approve_pairing("telegram", current["request_id"])
    assert reopened.authorized(_sender())[0]


def test_stale_pending_writer_does_not_restore_a_revoked_grant(tmp_path):
    path = tmp_path / "messaging.json"
    owner = _gateway(path, [_row("old", 7)], [{"platform": "telegram", "user_id": "7"}])
    stale = MessagingGateway(str(path))
    assert owner.revoke_pairing("telegram", 7)
    stale._record_pairing_request(replace(_sender(), user_id="8"))
    reopened = MessagingGateway(str(path))
    assert not reopened.authorized(_sender())[0]
    assert not reopened.approve_pairing("telegram", "old")
    current, = reopened.pairing_state()["pending"]
    assert current["user_id"] == "8"


@pytest.mark.parametrize("pending", [
    [_row("id", "7"), _row("id", "8")],
    [_row("id", "7"), _row("other", 7)],
    [_row("id", "")],
    [_row("id", True)],
    [_row("id", " 7")],
    [_row("id", "7\n8")],
])
def test_ambiguous_or_invalid_identity_does_not_mutate_pairing(tmp_path, pending):
    path = tmp_path / "messaging.json"
    gateway = _gateway(path, pending)
    original = path.read_bytes()
    for decide in (gateway.approve_pairing, gateway.deny_pairing):
        assert not decide("telegram", "id")
        assert not decide("telegram", " ")
        assert not decide(" ", "id")
    for user in ("", " ", None, False, [], "7\r8"):
        sender = replace(_sender(), user_id=user)
        assert not gateway.authorized(sender)[0]
        gateway._record_pairing_request(sender)
    assert gateway.pairing_state() == {"pending": pending, "approved": []}
    assert path.read_bytes() == original


def test_write_failure_never_grants_or_consumes_a_request(tmp_path, monkeypatch):
    path = tmp_path / "messaging.json"
    gateway = _gateway(path, [_row("id", "7")])
    original = gateway.pairing_state()

    def fail(config):
        raise OSError("synthetic write failure")

    monkeypatch.setattr(gateway, "save", fail)
    for decide in (gateway.approve_pairing, gateway.deny_pairing):
        with pytest.raises(OSError, match="synthetic write failure"):
            decide("telegram", "id")
        assert not gateway.authorized(_sender())[0]
        assert gateway.pairing_state() == original
        assert MessagingGateway(str(path)).pairing_state() == original


@pytest.mark.asyncio
async def test_operator_decisions_recheck_sender_and_publish_only_after_commit(tmp_path):
    from types import SimpleNamespace
    from unittest.mock import AsyncMock
    import ws_surface

    handlers = {}
    ws_surface.register(lambda name: lambda fn: handlers.setdefault(name, fn))
    gateway = _gateway(tmp_path / "messaging.json", [_row("10", "7"), _row("11", "8")])
    srv = SimpleNamespace(gateway=gateway, hub=SimpleNamespace(broadcast=AsyncMock()))
    ws = SimpleNamespace(send_json=AsyncMock())

    async def decide(action, **selection):
        msg = {"type": "messaging:pairing:" + action, "platform": "telegram", **selection}
        await handlers[msg["type"]](srv, ws, None, msg)

    for invalid in ({"request_id": "10", "user_id": None},
                    {"request_id": "10", "user_id": "8"},
                    {"request_id": 10}, {"request_id": "10", "user_id": True}):
        await decide("approve", **invalid)
    assert ws.send_json.await_count == 4
    srv.hub.broadcast.assert_not_awaited()
    await decide("deny", request_id="10", user_id="7")
    srv.hub.broadcast.assert_awaited_once_with(gateway.public_state())
    assert gateway.pairing_state() == {"pending": [_row("11", "8")], "approved": []}
    await decide("approve", request_id="10")
    assert ws.send_json.await_count == 5
    assert ws.send_json.await_args.args[0]["type"] == "messaging:error"
    await decide("approve", request_id="11")
    await decide("revoke", user_id=8)
    assert srv.hub.broadcast.await_count == 3
    assert gateway.pairing_state() == {"pending": [], "approved": []}

"""Native credential operations use a disposable store and an optional loopback model."""

import json
import os

import pytest

from tests import test_rust_host as api
from tests.test_rust_host import BINARY, finish, frame, native_session, provider, running, submit


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
FIRST = "local-only-fixture-token-1"
SECOND = "local-only-fixture-token-2"
MODEL = "VARIANT1_RUST_MODEL_CREDENTIALS"
SERVICE = "VARIANT1_RUST_SERVICE_CREDENTIALS"
PROVISION = "VARIANT1_RUST_PROVISION_CREDENTIALS"


@pytest.fixture
def selected(tmp_path, monkeypatch):
    original = api.environment
    key = str(tmp_path / "private/secretstore.key")
    selectors = {MODEL: key, SERVICE: key, PROVISION: "1"}

    def environment(root, owner):
        return {**original(root, owner), **selectors}

    monkeypatch.setattr(api, "environment", environment)
    yield selectors
    for path in (tmp_path / "host.log", tmp_path / "config/llm_config.json"):
        data = path.read_bytes()
        assert FIRST.encode() not in data and SECOND.encode() not in data


def safe(reply):
    wire = json.dumps(reply)
    assert all(secret not in wire for secret in [FIRST, SECOND, "fernet:", "dpapi:", "plain:"])
    return reply


def command(ws, op, req, provider="openai", *, rejected=False, **msg):
    ws.send(json.dumps({"type": "cloud:credential:" + op, "provider": provider, "request_id": req, **msg}))
    if rejected:
        reply = safe(frame(ws, "cloud:credential:rejected", request_id=req))
        assert reply["operation"] == op.split(":")[0] and reply["error"]
        return
    if op == "list":
        return safe(frame(ws, "cloud:credential:items", provider=provider, request_id=req))
    ack = safe(frame(ws, "cloud:credential:accepted", provider=provider, request_id=req))
    assert ack["operation"] == op.split(":")[0]
    items = safe(frame(ws, "cloud:credential:items", provider=provider, request_id=""))
    assert items["revision"] == ack["revision"]
    return ack, items, safe(frame(ws, "config"))


def voice_granted(config):
    return next(item["available"] for item in config["voice"]["tts"]["providers"] if item["id"] == "openai")


def options(ws, sid):
    ws.send(json.dumps({"type": "model:options", "id": sid, "request_id": "options"}))
    return safe(frame(ws, "model:options", request_id="options"))


def test_encrypted_pool_matches_python_metadata_and_refreshes_shared_speech(tmp_path, selected):
    from model_providers.credentials import CredentialPoolStore

    path = tmp_path / "config/llm_config.json"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            assert command(ws, "list", "empty")["items"] == []
            ack, items, config = command(ws, "add", "first", key=FIRST, label="First key", expected_revision=0)
            assert voice_granted(config)
            primary = ack["credential"]["id"]
            assert items["revision"] == 1 and items["items"][0]["id"] == primary
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
                frame(detached, "hello")
                command(detached, "list", "read", rejected=True)
                command(detached, "clear", "denied", rejected=True)
            before = path.read_bytes()
            command(ws, "add", "stale", key=SECOND, expected_revision=0, rejected=True)
            command(ws, "add", "wrong-host", key=SECOND, base_url="https://other.invalid", rejected=True)
            command(ws, "set", "untrusted", provider="service-web-brave", key=SECOND, rejected=True)
            command(ws, "add", "unsafe-label", key=SECOND, label=SECOND, rejected=True)
            assert path.read_bytes() == before
            ack, items, _ = command(ws, "add", "next", key=SECOND, label="Backup")
            secondary = ack["credential"]["id"]
            assert secondary != primary and items["items"][1]["priority"] == 1
            command(ws, "priority:set", "priority", priority=-70, credential_id=secondary)
            command(ws, "enable", "disable", enabled=False, credential_id=primary)
            _, items, _ = command(ws, "strategy:set", "strategy", strategy="round_robin")
            assert items["revision"] == 5
            document = json.loads(path.read_bytes())
            legacy = CredentialPoolStore(document, str.lower, lambda: pytest.fail("metadata read attempted to save"))
            snapshot = legacy.snapshot("openai")
            assert {key: items[key] for key in snapshot} == snapshot
            rows = document["cloud"]["credential_pools"]["openai"]
            assert all(row["base_url"] == "https://api.openai.com/v1" for row in rows)
            if os.name != "nt":
                from cryptography.fernet import Fernet
                store = Fernet((tmp_path / "private/secretstore.key").read_bytes())
                assert [store.decrypt(r["secret"].removeprefix("fernet:").encode()).decode() for r in rows] == [FIRST, SECOND]
            command(ws, "remove", "drop-backup", credential_id=secondary)
            _, items, config = command(ws, "enable", "enable", enabled=True, credential_id=primary)
            assert voice_granted(config) and items["revision"] == 7
        host.shutdown()
    selected.pop(PROVISION)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            assert command(ws, "list", "reloaded")["revision"] == 7
            _, items, config = command(ws, "clear", "remove-all")
            assert not voice_granted(config)
            assert items["items"] == [] and items["revision"] == 8
        host.shutdown()


def test_in_place_custom_model_rotation_revocation_and_no_unauthenticated_replay(tmp_path, provider, selected):
    name = "custom-fixture"
    path = tmp_path / "config/llm_config.json"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            original = options(ws, sid)["current"]
            assert original["provider"] == name
            for index, token in enumerate((FIRST, SECOND), start=1):
                provider.authorization = "Bearer " + token
                _, items, _ = command(ws, "set", f"set-{index}", name, key=token)
                assert items["items"][0]["base_url"] == provider.origin + "/v1"
                assert options(ws, sid)["current"] == original
                assert len(provider.calls) == index - 1
                submit(ws, sid, f"call-{index}", "use this account")
                assert finish(ws, sid, f"call-{index}") == "Answer from test-A"
                assert provider.auth_checks == [True] * index
            command(ws, "clear", "clear", name)
            hidden = options(ws, sid)
            assert hidden["current"] == original
            assert name not in {p["id"] for p in hidden["providers"]}
            assert json.loads(path.read_bytes())["cloud"]["credential_pools"][name] == []
            submit(ws, sid, "blocked", "cannot send")
            assert frame(ws, "chat:rejected", session_id=sid, ticket_id="blocked")["error"]
        host.shutdown()
    selected.clear()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            assert name not in {p["id"] for p in options(ws, sid)["providers"]}
            command(ws, "set", "unauthorized", name, key=SECOND, rejected=True)
        host.shutdown()
    assert len(provider.calls) == 2 and provider.auth_checks == [True, True]


def test_external_credential_change_blocks_stale_writes(tmp_path, selected):
    path = tmp_path / "config/llm_config.json"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            command(ws, "set", "save", secret=FIRST)
            document = json.loads(path.read_bytes())
            document["cloud"]["credential_pools"]["openai"][0]["enabled"] = False
            changed = json.dumps(document).encode()
            path.write_bytes(changed)
            command(ws, "list", "no-stale-list", rejected=True)
            command(ws, "set", "no-stale-save", key=SECOND, rejected=True)
            command(ws, "clear", "no-stale-clear", rejected=True)
            assert path.read_bytes() == changed
        host.shutdown()


def test_fresh_profile_connects_a_configured_model_without_changing_the_open_chat(tmp_path, selected):
    name = "opencode-zen"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            first = native_session(ws)
            before = options(ws, first)
            assert name not in {item["id"] for item in before["providers"]}
            command(ws, "set", "connect", name, key=FIRST)
            choices = options(ws, first)
            assert choices["current"] == before["current"]
            assert choices["default_source"] == "fallback"
            assert choices["default"]["provider"] == name
            model = choices["default"]["model"]
            ws.send(json.dumps({"type": "mode:set", "scope": "default", "mode": "cloud",
                                "provider": name, "model": model, "request_id": "pin"}))
            frame(ws, "mode:ack", request_id="pin", status="applied")
            ws.send('{"type":"chat:session:new","request_id":"next"}')
            second = frame(ws, "chat:session")["session"]["id"]
            assert second != first and options(ws, second)["current"]["model"] == model
            command(ws, "clear", "revoke", name)
            after = options(ws, second)
            assert name not in {item["id"] for item in after["providers"]}
            assert after["current"]["model"] == model
            assert options(ws, first)["current"] == before["current"]
        host.shutdown()


def test_missing_store_selector_file_blocks_reads_and_mutations(tmp_path, selected):
    path = tmp_path / "config/llm_config.json"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            command(ws, "set", "save", key=FIRST)
            stored = path.read_bytes()
            (tmp_path / "private/secretstore.key").unlink()
            command(ws, "list", "no-store", rejected=True)
            command(ws, "clear", "no-secret", rejected=True)
            assert path.read_bytes() == stored
        host.shutdown()

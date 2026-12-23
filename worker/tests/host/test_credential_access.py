"""Credential preferences are exercised with newly created, isolated profiles."""

import json
import os
import secrets

import pytest

from tests.host.test_host import BINARY, frame, native_session, running
from tests.packaging.test_onboarding import MODEL, SECRET, fresh, speech_key
from tests.packaging.test_packaged import bundle, copy_package


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
OFF = {"models": False, "services": False}
MODEL_ONLY = {**OFF, "models": True}
SERVICE_ONLY = {**OFF, "services": True}


def read(ws, *, allowed=True):
    req = secrets.token_hex(12)
    ws.send(json.dumps({"type": "credentials:access:get", "request_id": req}))
    reply = frame(ws, "credentials:access", request_id=req)
    if not allowed:
        assert reply["ok"] is False and "access" not in reply
        return
    state = reply["access"]
    assert len(state["revision"]) == 64 and int(state["revision"], 16) >= 0
    assert "secretstore.key" not in json.dumps(state) and SECRET not in json.dumps(state)
    return state


def save(ws, state, mode, choices, *, ok=True, **extras):
    req = secrets.token_hex(12)
    request = {"type": "credentials:access:set", "request_id": req, "mode": mode,
               "expected_revision": state["revision"], "approved": True, **choices, **extras}
    ws.send(json.dumps(request))
    reply = frame(ws, "credentials:access:saved", request_id=req)
    assert reply["ok"] is ok, reply
    assert ("error" not in reply) is ok


def test_create_switch_and_disable_never_change_running_capabilities(tmp_path, fresh):
    key = tmp_path / "private/secretstore.key"
    receipt = tmp_path / "private/credential-access"
    config = tmp_path / "config/llm_config.json"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            before = read(ws)
            assert before["key_state"] == "absent" and before["may_create"]
            assert before["current"] == before["saved"] == OFF
            assert not key.exists() and not receipt.exists()
            save(ws, before, "create", MODEL_ONLY)
            first = read(ws)
            assert first["current"] == OFF and first["saved"] == MODEL_ONLY
            assert first["restart_required"] and not first["may_create"]
            original = key.read_bytes()
            if os.name != "nt":
                assert not receipt.stat().st_mode & 0o077
                assert not key.stat().st_mode & 0o077
            assert original not in receipt.read_bytes()
            assert original not in json.dumps(first).encode()
            save(ws, before, "create", MODEL_ONLY, ok=False)
            speech_key(ws, False)
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            current = read(ws)
            assert current["current"] == current["saved"] == MODEL_ONLY
            assert not current["restart_required"] and current["may_use_existing"]
            save(ws, first, "use_existing", SERVICE_ONLY, ok=False)
            save(ws, current, "use_existing", SERVICE_ONLY)
            speech_key(ws, False)
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            current = read(ws)
            assert current["current"] == current["saved"] == SERVICE_ONLY
            speech_key(ws, True)
            saved = config.read_bytes()
            assert SECRET.encode() not in saved
            save(ws, current, "disable", OFF, ok=False)
            save(ws, read(ws), "disable", OFF)
            disabled = read(ws)
            assert disabled["restart_required"] and disabled["current"] == SERVICE_ONLY
            assert disabled["saved"] == OFF
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            assert read(ws)["current"] == OFF
            assert read(ws)["may_use_existing"]
            speech_key(ws, False)
        host.shutdown()
    assert key.read_bytes() == original
    assert config.read_bytes() == saved
    assert original not in (tmp_path / "host.log").read_bytes()


def test_moved_package_can_opt_in_without_environment_or_checkout(tmp_path, fresh, bundle):
    app, _, worker = bundle
    copy_package(worker)
    original = sorted(app.rglob("*"))
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            before = read(ws)
            assert before["source"] == "profile" and before["current"] == OFF
            save(ws, before, "create", SERVICE_ONLY)
            speech_key(ws, False)
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            active = read(ws)
            assert active["current"] == SERVICE_ONLY and not active["restart_required"]
            speech_key(ws, True)
        host.shutdown()
    assert sorted(app.rglob("*")) == original
    assert SECRET.encode() not in (tmp_path / "config/llm_config.json").read_bytes()


@pytest.mark.skipif(os.name == "nt", reason="Unix key material")
def test_swapped_key_cannot_encrypt_new_credentials_during_an_active_session(tmp_path, fresh):
    from cryptography.fernet import Fernet

    key = tmp_path / "private/secretstore.key"
    config = tmp_path / "config/llm_config.json"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            save(ws, read(ws), "create", SERVICE_ONLY)
        host.shutdown()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            before = read(ws)
            original, settings = key.read_bytes(), config.read_bytes()
            key.write_bytes(Fernet.generate_key())
            assert read(ws)["review_required"]
            save(ws, before, "use_existing", MODEL_ONLY, ok=False)
            speech_key(ws, False)
            assert config.read_bytes() == settings
            key.write_bytes(original)
            speech_key(ws, True)
        host.shutdown()


@pytest.mark.skipif(os.name == "nt", reason="Unix file ownership")
@pytest.mark.parametrize("kind", ["symlink", "hardlink", "fifo", "public"])
def test_reject_unsafe_private_receipt(tmp_path, fresh, kind):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            before = read(ws)
            parent = tmp_path / "private"
            parent.mkdir(mode=0o700, exist_ok=True)
            receipt = parent / "credential-access"
            original = tmp_path / "unrelated"
            original.write_bytes(b"untouched")
            original.chmod(0o600)
            if kind == "symlink":
                receipt.symlink_to(original)
            elif kind == "hardlink":
                receipt.hardlink_to(original)
            elif kind == "fifo":
                os.mkfifo(receipt)
            else:
                receipt.write_bytes(b"unverified")
                receipt.chmod(0o644)
            denied = read(ws)
            assert not denied["can_edit"] and denied["review_required"]
            save(ws, before, "create", SERVICE_ONLY, ok=False)
            assert not (parent / "secretstore.key").exists()
            assert original.read_bytes() == b"untouched"
        host.shutdown()


def test_only_approved_current_main_can_select_profile_key(tmp_path, fresh):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws, host.ws() as other:
            sid = native_session(ws)
            native_session(other)
            before = read(ws)
            with host.ws(f"&view_role=detached_chat&view_chat_id={sid}") as detached:
                native_session(detached)
                read(detached, allowed=False)
                save(detached, before, "create", SERVICE_ONLY, ok=False)
            for extra in [{"approved": False}, {"models": "false"}, {"path": "outside.key"},
                          {"services": False}, {"expected_revision": "0" * 64}]:
                save(ws, before, "create", SERVICE_ONLY, ok=False, **extra)
            save(ws, before, "use_existing", MODEL_ONLY, ok=False)
            assert not (tmp_path / "private/secretstore.key").exists()
            save(other, before, "create", SERVICE_ONLY)
            save(ws, before, "disable", OFF, ok=False)
            assert read(ws)["saved"] == SERVICE_ONLY
        host.shutdown()


@pytest.mark.parametrize("damage", ["missing", "changed", "receipt"])
def test_key_loss_and_receipt_damage_never_restore_permission(tmp_path, fresh, damage):
    key = tmp_path / "private/secretstore.key"
    receipt = tmp_path / "private/credential-access"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            save(ws, read(ws), "create", SERVICE_ONLY)
        host.shutdown()
    if damage == "missing":
        key.unlink()
    elif damage == "changed":
        from cryptography.fernet import Fernet

        key.write_bytes(Fernet.generate_key())
    else:
        receipt.write_bytes(b'{"models":true,"services":true}')
    original = key.read_bytes() if key.exists() else None
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            blocked = read(ws)
            assert blocked["review_required"] and blocked["key_state"] == "blocked"
            assert not blocked["may_create"] and not blocked["may_use_existing"]
            assert blocked["current"] == OFF
            save(ws, blocked, "create", SERVICE_ONLY, ok=False)
            save(ws, blocked, "use_existing", SERVICE_ONLY, ok=False)
            speech_key(ws, False)
        host.shutdown()
    assert (key.read_bytes() if key.exists() else None) == original


@pytest.mark.parametrize("keep_receipt", [False, True])
def test_no_repeat_reset_for_missing_profile_key(tmp_path, fresh, keep_receipt):
    key = tmp_path / "private/secretstore.key"
    receipt = tmp_path / "private/credential-access"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            save(ws, read(ws), "create", MODEL_ONLY)
        host.shutdown()
    key.unlink()
    if not keep_receipt:
        receipt.unlink()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            denied = read(ws)
            assert denied["can_edit"] is keep_receipt
            if keep_receipt:
                save(ws, denied, "disable", OFF)
                denied = read(ws)
            assert denied["key_state"] == "blocked" and denied["review_required"]
            assert not denied["can_edit"] and not denied["may_create"] and not denied["may_use_existing"]
            assert denied["saved"] == denied["current"] == OFF
        host.shutdown()
    assert not key.exists() and receipt.exists() is keep_receipt


def test_explicit_launch_selectors_take_precedence_and_are_read_only(tmp_path, fresh):
    key = tmp_path / "private/secretstore.key"
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            save(ws, read(ws), "create", SERVICE_ONLY)
        host.shutdown()
    fresh[MODEL] = str(key)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            current = read(ws)
            assert current["current"] == MODEL_ONLY and current["saved"] == SERVICE_ONLY
            assert current["source"] == "environment" and not current["can_edit"]
            save(ws, current, "disable", OFF, ok=False)
            speech_key(ws, False)
        host.shutdown()


def test_existing_ciphertext_blocks_a_late_first_key(tmp_path, fresh):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            first = read(ws)
            path = tmp_path / "config/llm_config.json"
            data = json.loads(path.read_bytes())
            data["cloud"]["keys"] = {"unknown": "synthetic-unreadable"}
            path.write_text(json.dumps(data))
            save(ws, first, "create", MODEL_ONLY, ok=False)
            assert not read(ws)["may_create"]
            assert not (tmp_path / "private/secretstore.key").exists()
        host.shutdown()

"""Operator decisions on dedicated speech credentials, without audio or network use."""

import base64
import json
import os
from types import SimpleNamespace

import pytest

from model_providers.credentials import CredentialPoolStore
from speech.providers import SpeechProviderError
from speech.xai import SpeechUnavailable
from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_credentials import FIRST, command, selected
from tests.test_rust_host_service_settings import settings
from tests.test_rust_host_speech import TOKENS, endpoint, options, request
from tests.test_rust_host_speech_review import read
from tests.test_rust_host_windows import moved, open_window, pinned
from tests.test_speech_service_destination import invoke, requests


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
ORIGIN = "https://api.openai.com/v1"


@pytest.fixture
def trusted(endpoint):
    path, _, calls, _ = endpoint
    cfg = json.loads(path.read_bytes())
    for capability in ("tts", "stt"):
        cfg["voice"][capability]["openai"].pop("base_url")
    path.write_text(json.dumps(cfg), encoding="utf-8")
    yield path
    assert not calls


def choices(receipt, enabled=True):
    listing = receipt["voice"]["credentials"]
    assert listing["schema"] == "variant1.speech-credentials.v1"
    assert listing["access"] is enabled
    rows = listing["items"]
    result = {(r["capability"], r["provider"]): r for r in rows}
    assert len(result) == len(rows)
    for (cap, provider), row in result.items():
        assert row["destination"].startswith("https://")
        assert type(row["stored"]) is bool and isinstance(row["shared_provider"], str)
        assert next(p for p in receipt["voice"][cap]["providers"] if p["id"] == provider)["destination"] == row["destination"]
    return result


def submit(ws, review, rid, capability="tts", operation="set", ok=False, **updates):
    body = dict(session_id=review["session_id"], expected_revision=review["revision"],
                approved=True, operation=operation, capability=capability,
                provider="openai", destination=ORIGIN)
    if operation == "set":
        body["key"] = TOKENS[capability]
    body.update(updates)
    request(ws, "speech:credential:save", rid, **body)
    result = frame(ws, "speech:credential:saved", request_id=rid,
                   session_id=review["session_id"], ok=ok)
    assert not any(key in json.dumps(result) for key in TOKENS.values())
    fields = {"type", "request_id", "session_id", "ok"}
    if ok:
        assert set(result) == fields | {"operation", "capability", "provider", "destination"}
        assert all(result[k] == body[k] for k in ("operation", "capability", "provider", "destination"))
    else:
        assert set(result) == fields | {"error"} and result["error"]


def test_dedicated_writes_are_single_use_encrypted_and_separate_from_model_keys(tmp_path, trusted, options):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        initial = read(ws, sid)
        rows = choices(initial)
        assert all(not rows[(cap, "openai")]["stored"] for cap in TOKENS)
        submit(ws, initial, "save-tts", ok=True)
        saved = trusted.read_bytes()
        submit(ws, initial, "repeat")
        assert saved == trusted.read_bytes()
        stt = read(ws, sid)
        assert choices(stt)[("tts", "openai")]["stored"]
        assert not choices(stt)[("stt", "openai")]["stored"]
        submit(ws, stt, "save-stt", "stt", ok=True)
        submit(ws, read(ws, sid), "replace-tts", key="replacement-speech-credential", ok=True)
        host.shutdown()
    saved = json.loads(trusted.read_bytes())
    assert saved["other_settings"] == {"unrelated": 123}
    assert [saved["cloud"]["credential_revisions"][f"service-{cap}-openai"] for cap in ("tts", "stt")] == [2, 1]
    assert all(v.encode() not in trusted.read_bytes() for v in (*TOKENS.values(), "replacement-speech-credential"))
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        both = read(ws, sid)
        assert all(choices(both)[(cap, "openai")]["stored"] for cap in TOKENS)
        submit(ws, both, "clear", operation="clear", ok=True)
        rows = choices(read(ws, sid))
        assert not rows[("tts", "openai")]["stored"] and rows[("stt", "openai")]["stored"]
        submit(ws, read(ws, sid), "empty", operation="clear")
        host.shutdown()
    after = json.loads(trusted.read_bytes())
    assert after["cloud"]["credential_pools"]["service-stt-openai"] == saved["cloud"]["credential_pools"]["service-stt-openai"]
    assert "service-tts-openai" not in after["cloud"]["credential_pools"]
    assert after["voice"] == saved["voice"]


def test_unavailable_access_and_unreviewable_destinations_are_read_only(tmp_path, endpoint):
    path, base, calls, _ = endpoint
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        review = read(ws, native_session(ws))
        assert not choices(review, False)
        submit(ws, review, "no-store", destination=base)
        host.shutdown()
    assert not calls and path.read_bytes() == before


def test_clearing_the_override_preserves_the_shared_model_account(tmp_path, trusted, selected):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        command(ws, "add", "shared", key=FIRST)
        account = settings(ws)["tts:openai"]
        assert account["source"] == "account"
        model = json.loads(trusted.read_bytes())["cloud"]["credential_pools"]["openai"]
        view = read(ws, sid)
        row = choices(view)[("tts", "openai")]
        assert row["shared_provider"] == "openai" and not row["stored"]
        submit(ws, view, "dedicated", ok=True)
        assert settings(ws)["tts:openai"]["source"] == "stored"
        submit(ws, read(ws, sid), "clear-override", operation="clear", ok=True)
        assert settings(ws)["tts:openai"] == account
        assert json.loads(trusted.read_bytes())["cloud"]["credential_pools"]["openai"] == model
        host.shutdown()


def test_multiple_existing_keys_cannot_be_silently_consolidated(tmp_path, trusted, options):
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        submit(ws, read(ws, native_session(ws)), "store", ok=True)
        host.shutdown()
    saved = json.loads(trusted.read_bytes())
    pool = saved["cloud"]["credential_pools"]["service-tts-openai"]
    pool.append({**pool[0], "id": "another-credential"})
    trusted.write_text(json.dumps(saved), encoding="utf-8")
    before = trusted.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        view = read(ws, sid)
        assert ("tts", "openai") not in choices(view)
        submit(ws, view, "replace")
        submit(ws, read(ws, sid), "delete", operation="clear")
        host.shutdown()
    assert trusted.read_bytes() == before


def test_loopback_override_cannot_receive_an_operator_key(tmp_path, endpoint, options):
    path, base, calls, _ = endpoint
    before = path.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        review = read(ws, sid)
        assert ("tts", "openai") not in choices(review)
        submit(ws, review, "untrusted", destination=base)
        submit(ws, read(ws, sid), "spoofed")
        host.shutdown()
    assert not calls and path.read_bytes() == before


def test_declined_malformed_and_mismatched_decisions_never_save(tmp_path, trusted, options):
    before = trusted.read_bytes()
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        choices(read(ws, sid))
        for n, changes in enumerate([
            {"approved": False}, {"key": "key\nsuffix"}, {"key": ""}, {"key": "x" * 8193},
            {"key": " x"}, {"key": None}, {"provider": "local"}, {"destination": ORIGIN + "/"},
            {"destination": "https://untrusted.invalid"}, {"extra": True},
            {"operation": "clear", "key": "unused"}, {"operation": "add"},
        ]):
            review = read(ws, sid)
            submit(ws, review, f"wrong-{n}", **changes)
            submit(ws, review, f"spent-{n}")
            assert trusted.read_bytes() == before
        host.shutdown()


def test_other_window_changes_transfer_and_key_rotation_invalidate_the_review(tmp_path, trusted, options):
    with running(tmp_path, mode="native") as host, host.ws() as ws, host.ws() as other:
        sid = native_session(ws)
        assert native_session(other) == sid
        old = read(ws, sid)
        choices(old)
        submit(other, old, "stolen")
        submit(other, read(other, sid), "set", ok=True)
        submit(other, read(other, sid), "clear", operation="clear", ok=True)
        before = trusted.read_bytes()
        submit(ws, old, "restored")
        review = read(ws, sid)
        with host.ws(pinned(sid, view_handoff=1)) as detached:
            window = open_window(detached, sid)
            moved(ws, detached, sid, window)
            submit(detached, review, "detached")
            moved(detached, ws, sid, window, "return", "dock")
        submit(ws, review, "returned")
        assert trusted.read_bytes() == before
        decision = read(ws, sid)
        cfg = json.loads(before)
        cfg["other_settings"]["changed"] = True
        trusted.write_text(json.dumps(cfg), encoding="utf-8")
        changed = trusted.read_bytes()
        submit(ws, decision, "different")
        fresh = read(ws, sid)
        if os.name == "nt":
            # Windows uses current-user DPAPI, so replace the test credential through the other window.
            submit(other, read(other, sid), "rotate", key="replacement-speech-credential", ok=True)
            rotated = trusted.read_bytes()
            assert rotated != changed
        else:
            options.write_bytes(base64.urlsafe_b64encode(os.urandom(32)))
            rotated = changed
        submit(ws, fresh, "rotated")
        assert trusted.read_bytes() == rotated
        host.shutdown()


@pytest.mark.asyncio
@pytest.mark.parametrize("capability", ["tts", "stt"])
@pytest.mark.parametrize("provider", ["openai", "xai"])
async def test_rollback_keeps_the_reviewed_speech_key_at_its_original_address(
        tmp_path, trusted, options, monkeypatch, requests, capability, provider):
    origin = ORIGIN if provider == "openai" else "https://api.x.ai/v1"
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        sid = native_session(ws)
        submit(ws, read(ws, sid), "save-before-rollback", capability, ok=True,
               provider=provider, destination=origin)
        host.shutdown()
    saved = trusted.read_bytes()
    monkeypatch.setenv("VARIANT1_SECRETSTORE_KEY", str(options))
    pool = CredentialPoolStore(json.loads(saved), lambda name: name, lambda: None)
    router = SimpleNamespace(credential_pools=pool)
    await invoke(router, capability, provider, "")
    request, = requests.sent
    assert str(request.url).startswith(origin + "/")
    assert request.headers["authorization"] == "Bearer " + TOKENS[capability]
    changed = "https://changed.invalid/v1"
    if provider == "xai":
        pool.cfg["cloud"]["credential_pools"][f"service-{capability}-xai"][0]["base_url"] = changed
    with pytest.raises((SpeechProviderError, SpeechUnavailable)):
        await invoke(router, capability, provider, changed)
    assert requests.sent == [request]
    assert trusted.read_bytes() == saved

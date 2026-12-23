"""Real development and installed-layout startup with initially empty disposable profiles."""

import json
import os
import subprocess

import pytest

from tests.host import test_host as api
from tests.host.test_host import BINARY, ROOT, frame, native_session, running
from tests.packaging.test_packaged import bundle


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
MODEL = "VARIANT1_RUST_MODEL_CREDENTIALS"
SERVICE = "VARIANT1_RUST_SERVICE_CREDENTIALS"
PROVISION = "VARIANT1_RUST_PROVISION_CREDENTIALS"
SECRET = "synthetic-onboarding-only"


@pytest.fixture
def fresh(tmp_path_factory, monkeypatch):
    # The common fixture seeds a model file. Build its environment on a separate
    # empty template so that the host under test is the only settings writer.
    template = tmp_path_factory.mktemp("environment")
    (template / "config").mkdir()
    (template / "config/llm_config.json").write_bytes(b"{}")
    original = api.environment
    changes = {}

    def environment(profile, owner):
        values = {name: value.replace(str(template), str(profile))
                  for name, value in original(template, owner).items()}
        return {**values, **changes}

    monkeypatch.setattr(api, "environment", environment)
    return changes


def speech_key(ws, allowed):
    ws.send(json.dumps({"type": "speech:credential:set", "request_id": "save", "provider": "openai",
                        "capability": "tts", "key": SECRET}))
    response = frame(ws, "speech:accepted" if allowed else "speech:rejected", request_id="save")
    assert SECRET not in json.dumps(response)


def openai_ready(message):
    return next(row["available"] for row in message["voice"]["tts"]["providers"] if row["id"] == "openai")


def refused(profile, reason):
    record = profile / "backend.json"
    env = api.environment(profile, os.getpid())
    proc = subprocess.run(
        [api.BINARY, "--app-root", str(api.ROOT), "--port-file", str(record), "--port", "0"],
        cwd=profile, env={**env, "VARIANT1_RUST_HOST_MODE": "native"},
        capture_output=True, timeout=12,
    )
    assert proc.returncode != 0 and reason in proc.stderr, proc.stderr[-1000:]
    assert not record.exists()
    return proc.returncode


def test_empty_profile_uses_only_shipped_defaults_and_preserves_user_edits(tmp_path, fresh, tmp_path_factory):
    other = tmp_path_factory.mktemp("unselected")
    override = other / "llm_config.json"
    override.write_bytes(b'{"mode":"cloud","voice":{"speed":3.75}}')
    fresh.update(VARIANT1_CONFIG=str(other), VARIANT1_LLM_CONFIG=str(override))
    config = tmp_path / "config"
    assert not config.exists()
    with running(tmp_path, mode="native") as host:
        for name in ("llm_config", "tools", "messaging"):
            active = config / (name + ".json")
            assert active.read_bytes() == (ROOT / "config" / (name + ".default.json")).read_bytes()
            if os.name != "nt":
                assert not active.stat().st_mode & 0o077
        with host.ws() as ws:
            native_session(ws)
            speech_key(ws, False)
            ws.send('{"type":"tts:set","key":"speed","value":1.75,"request_id":"voice"}')
            frame(ws, "speech:accepted", request_id="voice")
            assert frame(ws, "engine")["voice"]["tts"]["speed"] == 1.75
        host.shutdown()
    active = config / "llm_config.json"
    custom = json.loads(active.read_bytes())
    custom["unrelated_field"] = {"custom": "preserve"}
    before = json.dumps(custom, separators=(",", ":")).encode()
    active.write_bytes(before)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            ws.send('{"type":"config:get","request_id":"reload"}')
            assert frame(ws, "config", request_id="reload")["voice"]["tts"]["speed"] == 1.75
        host.shutdown()
    assert active.read_bytes() == before
    assert override.read_bytes() == b'{"mode":"cloud","voice":{"speed":3.75}}'
    assert not (tmp_path / "private").exists()


def test_credential_selections_are_separate_and_missing_key_is_never_regenerated(tmp_path, fresh):
    key = tmp_path / "private/secretstore.key"
    settings = tmp_path / "config/llm_config.json"
    fresh.update({MODEL: str(key), PROVISION: "1"})
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            speech_key(ws, False)
        host.shutdown()
    original = key.read_bytes()
    assert original
    if os.name != "nt":
        assert not key.stat().st_mode & 0o077
    fresh.clear()
    fresh[SERVICE] = str(key)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            speech_key(ws, True)
            assert openai_ready(frame(ws, "engine"))
        host.shutdown()
    encrypted = settings.read_bytes()
    assert SECRET.encode() not in encrypted and key.read_bytes() == original
    fresh.clear()
    fresh["VARIANT1_SECRETSTORE_KEY"] = str(key)
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            ws.send('{"type":"config:get","request_id":"off"}')
            assert not openai_ready(frame(ws, "config", request_id="off"))
            speech_key(ws, False)
        host.shutdown()
    assert settings.read_bytes() == encrypted
    log = (tmp_path / "host.log").read_bytes()
    assert SECRET.encode() not in log and original not in log
    fresh.update({SERVICE: str(key), MODEL: str(key), PROVISION: "1"})
    key.unlink()
    refused(tmp_path, b"restore the existing native credential key")
    assert not key.exists() and settings.read_bytes() == encrypted


@pytest.mark.parametrize(("selector", "reason"), [
    ("maybe", b"invalid native credential provisioning selector"),
    ("1", b"provisioning requires an explicit native profile key choice"),
])
def test_provisioning_without_explicit_path_is_rejected(tmp_path, fresh, selector, reason):
    fresh[PROVISION] = selector
    refused(tmp_path, reason)
    assert not (tmp_path / "private").exists()
    assert not (tmp_path / "config").exists()


def test_relocated_package_boots_without_checkout_or_writable_install(tmp_path, fresh, bundle):
    app, _, worker = bundle
    from tests.packaging.test_packaged import copy_package

    copy_package(worker)
    assert not (app / "worker").exists()
    assert not (app / "backend").exists()
    fresh.update({SERVICE: str(tmp_path / "private/secretstore.key"), PROVISION: "1"})
    original = sorted(app.rglob("*"))
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            native_session(ws)
            speech_key(ws, True)
        host.shutdown()
    assert sorted(app.rglob("*")) == original
    assert (tmp_path / "config/tools.json").is_file()
    assert (tmp_path / "config/messaging.json").is_file()
    assert SECRET.encode() not in (tmp_path / "config/llm_config.json").read_bytes()

"""Probe a synthetic inference node with an isolated, destination-scoped test credential."""

import json
import os

import pytest

from tests.test_rust_host import BINARY, frame, native_session, running
from tests.test_rust_host_credentials import FIRST, selected
from tests.test_rust_host_inference import ask, save
from tests.test_rust_host_recipes import edit, local_api

pytestmark = [
    pytest.mark.skipif(not BINARY, reason="requires the Rust host"),
    pytest.mark.skipif(os.name != "posix", reason="the fixture uses a disposable Unix key"),
]


def configure(tmp_path, base, management):
    from cryptography.fernet import Fernet

    secret = tmp_path / "private/secretstore.key"
    secret.parent.mkdir(mode=0o700)
    secret.write_bytes(Fernet.generate_key())
    secret.chmod(0o600)
    token = "fernet:" + Fernet(secret.read_bytes()).encrypt(FIRST.encode()).decode()
    key = "service-node-example"
    settings = tmp_path / "config/llm_config.json"
    settings.parent.mkdir()
    settings.write_text(json.dumps({"mode": "local", "cloud": {
        "keys": {key: token}, "provider_options": {key: {"base_url": base}},
    }}))
    save(tmp_path, "remote_nodes", [{
        "id": "example", "name": "example", "enabled": True, "updated_at": 1,
        "base_url": base, "management_url": management, "api_key_env": "",
    }])
    return settings


def test_probe_never_forwards_stored_token_to_edited_origin_or_separate_management(tmp_path, selected):
    with local_api() as (base, seen), local_api() as (other, management):
        settings = configure(tmp_path, base, other)
        original = settings.read_bytes()
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            native_session(ws)
            assert not seen and not management
            result = ask(ws, "inference:node:probe", id="example", expected_updated_at=1)
            assert result["ready"] and FIRST not in json.dumps(result)
            assert seen == [("/v1/models", f"Bearer {FIRST}")]
            assert len(management) == 5 and all(auth is None for _, auth in management)
            assert frame(ws, "inference:nodes")["items"][0]["probe"]["ready"]
            saved, nodes = edit(ws, "node:save", "node", expected_updated_at=1,
                                node={"id": "example", "base_url": other, "api_key_env": ""})
            assert not nodes[0]["probe"]
            stamp = saved["node"]["updated_at"]
            assert ask(ws, "inference:node:probe", "error", id="example", expected_updated_at=stamp)
        with running(tmp_path, mode="native") as host, host.ws() as ws:
            native_session(ws)
            assert ask(ws, "inference:node:probe", "error", id="example", expected_updated_at=stamp)
        assert len(seen) == 1 and len(management) == 5
        assert settings.read_bytes() == original

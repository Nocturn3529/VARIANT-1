"""Foundry handoff between native settings and the Python router without provider calls."""

import json
import os
from contextlib import contextmanager

import pytest

from tests import test_rust_host as api
from tests.test_rust_host_foundry import (
    BASE, BINARY, FIRST, MODEL, NAME, SECOND, command, config, entry, frame, inventory,
    native_session, options, proposal, running, safe, save, selected, set_key, settings,
)

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the native Rust host")


@contextmanager
def python_router(monkeypatch, settings, selected):
    root = settings.parent.parent
    env = api.environment(root, os.getpid())
    env["VARIANT1_SECRETSTORE_KEY"] = selected["VARIANT1_RUST_MODEL_CREDENTIALS"]
    with monkeypatch.context() as isolated:
        isolated.setattr(os, "environ", env)
        from llm_router import LLMRouter
        from llm_router_config import load_llm_config

        yield LLMRouter(load_llm_config(str(settings)), str(root), config_path=str(settings))


def test_python_reads_and_preserves_native_foundry_selection(tmp_path, settings, selected, monkeypatch):
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            save(ws, "setup", proposal(), accepted=True)
            item = set_key(ws, "bind", 1)
            ws.send(json.dumps({"type": "mode:set", "request_id": "choose", "scope": "default",
                                "mode": "cloud", "provider": NAME, "model": MODEL}))
            assert safe(frame(ws, "mode:ack", request_id="choose"))["status"] == "applied"
        host.shutdown()

    cloud = json.loads(settings.read_bytes())["cloud"]
    assert cloud["provider"] == NAME and cloud[f"{NAME}_model"] == MODEL
    assert cloud["provider_options"][NAME]["base_url"] == BASE
    with python_router(monkeypatch, settings, selected) as router:
        assert router.mode == "cloud" and router.cloud_provider == NAME
        assert router.get_cloud_model() == router.get_cloud_model("AZURE_AI_FOUNDRY") == MODEL
        assert router.credential_pools.snapshot("azure") == {
            "items": [item], "revision": 2, "strategy": "priority",
        }
        lease, = router._credential_leases("azure-ai-foundry")
        assert lease.credential_id == item["id"] and lease.secret == FIRST
        assert router.provider_base_url(NAME) == router.provider_base_url(NAME, lease) == BASE
        assert router._openai_url(BASE, "chat/completions") == BASE + "/chat/completions"
        router.commit_default_model_route("cloud", provider="AZURE_AI_FOUNDRY", model=MODEL)
    assert json.loads(settings.read_bytes())["cloud"] == cloud

    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == sid
            inventory(ws, 2, BASE, MODEL, keyed=True)
            assert command(ws, "list", "readback", NAME)["items"] == [item]
        host.shutdown()


def test_python_unbound_key_requires_explicit_native_replacement(tmp_path, settings, selected, monkeypatch):
    if os.name == "nt":
        # DPAPI writes no key file. Provision the native marker before Python adds the unbound fixture.
        with running(tmp_path, mode="native") as host:
            host.shutdown()
    with python_router(monkeypatch, settings, selected) as router:
        router.set_provider_options("azure", {"base_url": BASE})
        old = router.replace_cloud_credential("azure-ai-foundry", FIRST)
        router.commit_default_model_route("cloud", provider=NAME, model=MODEL)
        lease, = router._credential_leases(NAME)
        assert lease.base_url == "" and lease.secret == FIRST
        assert router.provider_base_url(NAME, lease) == BASE

    before = settings.read_bytes()
    with running(tmp_path, mode="native") as host:
        with host.ws() as ws:
            sid = native_session(ws)
            row = entry(config(ws), NAME)
            assert row["base_url"] == BASE and row["model"] == MODEL
            assert row["credential_count"] == 1 and not row["api_key_configured"] and not row["configured"]
            pool = command(ws, "list", "old", NAME)
            item, = pool["items"]
            assert pool["revision"] == 1 and item["id"] == old["id"] and not item["base_url"]
            assert NAME not in {p["id"] for p in options(ws, sid)["providers"]}
            command(ws, "add", "mixed", NAME, key=SECOND, expected_revision=1, base_url=BASE, rejected=True)
            assert settings.read_bytes() == before
            command(ws, "clear", "clear", NAME, expected_revision=1)
            inventory(ws, 2, BASE, MODEL)
            new = set_key(ws, "replace", 2, key=SECOND)
            inventory(ws, 3, BASE, MODEL, keyed=True)
            assert NAME in {p["id"] for p in options(ws, sid)["providers"]}
        host.shutdown()

    with python_router(monkeypatch, settings, selected) as router:
        lease, = router._credential_leases(NAME)
        assert lease.credential_id == new["id"] != old["id"]
        assert lease.secret == SECOND and lease.base_url == BASE

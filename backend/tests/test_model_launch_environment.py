"""Private host selectors cannot become local model runtime options."""

import asyncio
import json
import os
from types import SimpleNamespace

import pytest

from model_runtime import llama_runtime, llama_server, runtime_installer
from model_runtime.runtime_recipes import RuntimeRecipeManager
from tests.test_rust_host import BINARY, native_session, running


HOST = {"VARIANT1_SECRETSTORE_KEY": "key-path", "Variant1_Rust_Owner": "owner-path"}
PUBLIC = {"VARIANT1_RUSTIC": "ordinary", "MODEL_FIXTURE": "visible"}
MODEL = {"id": "demo", "name": "Example", "runtime_id": "vllm", "model": "test", "port": 6123}


async def ignore(*_):
    pass


def manager(tmp_path):
    return RuntimeRecipeManager(str(tmp_path), SimpleNamespace(), SimpleNamespace(), ignore)


def historical(tmp_path):
    path = tmp_path / "data/inference/recipes.json"
    path.parent.mkdir(parents=True)
    row = {**MODEL, "environment": {**PUBLIC, **HOST}}
    path.write_text(json.dumps({"version": 1, "items": [row]}), encoding="utf-8")
    return path, path.read_bytes()


def test_discovery_and_runtime_verification_pass_only_public_environment(tmp_path, monkeypatch):
    binary = tmp_path / "llama-server"
    binary.touch()
    engine = llama_server.LlamaServer({"binary": str(binary)}, str(tmp_path))
    seen = []

    def intercept(argv, **kwargs):
        seen.append(kwargs.get("env"))
        return SimpleNamespace(stdout="version: b42\n--host --port", stderr="", returncode=0)

    monkeypatch.setattr(os, "environ", {**PUBLIC, **HOST})
    monkeypatch.setattr(llama_server, "_RUNTIME_FLAG_CACHE", {})
    monkeypatch.setattr(runtime_installer.subprocess, "run", intercept)
    assert engine._probe_runtime_flags_sync()[0] >= {"--host", "--port"}
    assert llama_runtime.verify_install(tmp_path, "b42") == "version: b42"
    assert runtime_installer._run_text(["fixture"])[0] == 0
    assert seen == [PUBLIC, PUBLIC, PUBLIC]


@pytest.mark.asyncio
async def test_installer_and_server_start_strip_private_settings(tmp_path, monkeypatch):
    installer = runtime_installer.RuntimeInstaller(str(tmp_path), ignore)
    engine = llama_server.LlamaServer({"binary": str(tmp_path / "fixture")}, str(tmp_path))
    seen = []

    async def intercept(*_, **kwargs):
        seen.append(kwargs.get("env"))
        raise FileNotFoundError("fixture only")

    monkeypatch.setattr(os, "environ", {**PUBLIC, **HOST})
    monkeypatch.setattr(asyncio, "create_subprocess_exec", intercept)
    monkeypatch.setattr(engine, "preflight", lambda: None)
    monkeypatch.setattr(engine, "_probe_runtime_flags", ignore)
    monkeypatch.setattr(engine, "_build_args", lambda **_: ["fixture"])
    monkeypatch.setattr(llama_server, "tcp_port_is_free", lambda *_: True)
    with pytest.raises(RuntimeError, match="command not found"):
        await installer._run_command({}, ["fixture"])
    with pytest.raises(llama_server.LocalEngineError, match="fixture only"):
        await engine.start()
    assert seen == [PUBLIC, PUBLIC]


@pytest.mark.parametrize("kind", ["local", "managed_wsl"])
def test_model_command_checks_environment_before_child_and_exports(tmp_path, monkeypatch, kind):
    recipes = manager(tmp_path)
    monkeypatch.setattr(os, "environ", {**PUBLIC, **HOST})
    target = {"python": "python", "kind": kind, "distro": "Example", "executable": "wsl"}
    row = {**MODEL, "gpu_ids": [0, 2], "environment": {"MODEL_FIXTURE": "override"}}
    command, env = recipes._command(row, target)
    assert env == {**PUBLIC, "MODEL_FIXTURE": "override", "CUDA_VISIBLE_DEVICES": "0,2"}
    assert ("export MODEL_FIXTURE=override" in command[-1]) == (kind == "managed_wsl")
    with pytest.raises(ValueError, match="reserved"):
        recipes._command({**row, "environment": HOST}, target)


@pytest.mark.asyncio
async def test_old_recipe_stays_intact_and_cannot_evict_or_relaunch(tmp_path, monkeypatch):
    path, before = historical(tmp_path)
    recipes = manager(tmp_path)
    original = recipes.get("demo")
    assert original["environment"] == {**PUBLIC, **HOST}
    page, = recipes.list()["items"]
    assert page["launch_options_redacted"] and not page["environment"]
    assert all(value not in json.dumps(page) for value in HOST.values())
    recipes.active_recipe_id = "retained"

    async def no_evict(**_):
        pytest.fail("eviction started")

    monkeypatch.setattr(recipes, "_evict_unlocked", no_evict)
    recipes._work = SimpleNamespace(jobs=SimpleNamespace(list=lambda **_: []))
    with pytest.raises(ValueError, match="reserved"):
        recipes.start_launch("demo")
    with pytest.raises(ValueError, match="reserved"):
        await recipes._launch_owned(original)
    recipes._schedule_restart("demo")
    with pytest.raises(ValueError, match="reserved"):
        recipes.save(page)
    assert recipes.active_recipe_id == "retained" and path.read_bytes() == before


@pytest.mark.parametrize("name", [*HOST, "  VaRiAnT1_RuSt_Padded  "])
def test_new_recipe_refuses_private_names_before_writing(tmp_path, name):
    recipes = manager(tmp_path)
    with pytest.raises(ValueError, match="reserved"):
        recipes.save({**MODEL, "environment": {name: "synthetic"}})
    assert not (tmp_path / "data/inference/recipes.json").exists()
    assert recipes.save({**MODEL, "environment": PUBLIC})["environment"] == PUBLIC


@pytest.mark.skipif(not BINARY, reason="requires the native Rust host")
def test_native_save_refuses_private_names_without_rewriting_existing_rows(tmp_path):
    path, before = historical(tmp_path)
    with running(tmp_path, mode="native") as host, host.ws() as ws:
        native_session(ws)
        for index, name in enumerate(HOST):
            key = f"reserved-{index}"
            ws.send(json.dumps({"type": "inference:recipe:save", "request_id": key,
                                "recipe": {**MODEL, "environment": {name: "synthetic"}}}))
            for _ in range(16):
                reply = json.loads(ws.recv(timeout=4))
                if reply.get("request_id") == key:
                    break
            assert reply.get("request_id") == key and reply["type"] == "error"
            assert reply["error"] == "inference_change_rejected"
            assert "synthetic" not in json.dumps(reply)
    assert path.read_bytes() == before

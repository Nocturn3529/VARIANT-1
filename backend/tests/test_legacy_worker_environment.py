"""Exercise legacy subprocess settings without launching an external application."""

import asyncio
import os

import pytest

from extensions.mcp_v2 import McpV2Error, McpV2Service, child_environment
from extensions.worker_host import _WorkerProcess
from session_catalog.mutation_worker_client import MutationWorkerClient


HOST = {
    "VARIANT1_RUST_SYNTHETIC": "host-value",
    "vArIaNt1_rUsT_fIxTuRe": "host-path",
    "Variant1_SecretStore_Key": "key-path",
}
VISIBLE = {"VARIANT1_RUSTIC": "ordinary", "APP_FIXTURE": "ok"}


@pytest.fixture
def parent(monkeypatch):
    source = {**HOST, **VISIBLE}
    monkeypatch.setattr(os, "environ", dict(source))
    yield
    assert source.items() <= os.environ.items()


def test_mutation_keeps_its_own_gate_but_not_parent_settings(parent, tmp_path):
    env = MutationWorkerClient._environment(str(tmp_path), "test-file", "test-ticket")
    assert HOST.keys().isdisjoint(env)
    assert VISIBLE.items() <= env.items()
    assert env["VARIANT1_KERNEL_GATE_FILE"] == "test-file"
    assert env["VARIANT1_KERNEL_GATE_TOKEN"] == "test-ticket"
    assert env["TEMP"] == env["TMP"] == str(tmp_path)


@pytest.mark.asyncio
async def test_plugin_launch_filters_host_names_and_ambient_credentials(parent, monkeypatch, tmp_path):
    seen = []

    async def intercept(*args, **kwargs):
        seen.append(kwargs["env"])
        raise FileNotFoundError("fixture stopped before dispatch")

    process = _WorkerProcess(
        package_digest="synthetic", config_path=tmp_path / "manifest.json",
        command=["unused"], cwd=str(tmp_path), generation=1, startup_deadline_s=1,
    )
    monkeypatch.setattr(asyncio, "create_subprocess_exec", intercept)
    with monkeypatch.context() as scoped:
        scoped.setenv("SERVICE_TOKEN", "unrelated")
        with pytest.raises(FileNotFoundError, match="fixture stopped"):
            await process.start()
    assert len(seen) == 1
    assert VISIBLE.items() <= seen[0].items()
    assert HOST.keys().isdisjoint(seen[0]) and "SERVICE_TOKEN" not in seen[0]


def test_stdio_server_keeps_only_intended_service_environment(parent, monkeypatch):
    with monkeypatch.context() as scoped:
        scoped.setenv("AMBIENT_API_KEY", "unrelated")
        env = child_environment({"SERVER_TOKEN": "fixture"})
    assert VISIBLE.items() <= env.items()
    assert HOST.keys().isdisjoint(env)
    assert "AMBIENT_API_KEY" not in env and env["SERVER_TOKEN"] == "fixture"


@pytest.mark.asyncio
@pytest.mark.parametrize("key", HOST)
async def test_explicit_host_settings_cannot_replace_a_checked_stdio_connection(parent, key):
    calls = []

    async def open_stub(spec):
        calls.append(spec)
        return object()

    service = McpV2Service(opener=open_stub)
    spec = {"transport": "stdio", "command": ["unused"], "env": {"SERVER_TOKEN": "fixture"}}
    status = await service.connect("example", spec)
    try:
        with pytest.raises(McpV2Error, match="invalid MCP environment name"):
            await service.connect("example", {**spec, "env": {key: "rejected"}})
        with pytest.raises(McpV2Error, match="invalid MCP environment name"):
            child_environment({key: "rejected"})
        assert service.status("example") == status
        assert calls == [spec]
    finally:
        await service.disconnect("example")

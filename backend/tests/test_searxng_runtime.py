import asyncio
import os
from pathlib import Path
import stat
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest

from web_search import container_runtime as local, searxng as sx


@pytest.fixture
def isolated(monkeypatch, tmp_path):
    home = tmp_path / "fixture-home"
    injected = {
        "DOCKER_HOST": "tcp://remote.invalid:2376",
        "DOCKER_CONFIG": str(home / "unreviewed"),
        "DOCKER_CONTEXT": "remote-test",
        "DOCKER_AUTH_CONFIG": "synthetic",
        "CONTAINER_HOST": "ssh://host.invalid",
        "CONTAINER_CONNECTION": "unreviewed",
        "REGISTRY_AUTH_FILE": str(home / "ambient.json"),
        "OPENAI_API_KEY": "synthetic",
        "VARIANT1_RUST_GOOGLE_OAUTH_CLIENT": "synthetic",
        "HTTPS_PROXY": "http://proxy.invalid",
        "HOME": str(home),
        "XDG_RUNTIME_DIR": str(home / "run"),
        "SystemRoot": str(tmp_path / "OS"),
    }
    for key, value in injected.items():
        monkeypatch.setenv(key, value)
    def paths(kind):
        name = kind + (".exe" if local.sys.platform == "win32" else "")
        path = tmp_path / name
        path.write_bytes(b"inert")
        path.chmod(0o700)
        return [str(path)]

    monkeypatch.setattr(local, "_paths", paths)
    monkeypatch.setattr(local, "docker_endpoint", Mock(return_value="unix:///fixture/docker.sock"))
    monkeypatch.setattr(sx, "attach_process_and_reap", AsyncMock(return_value=None))
    return injected


@pytest.mark.asyncio
@pytest.mark.parametrize("platform,kind,selector", [
    ("linux", "docker", ["--host", "unix:///fixture/docker.sock"]),
    ("darwin", "docker", ["--host", "unix:///fixture/docker.sock"]),
    ("win32", "docker.exe", ["--host", "npipe:////./pipe/docker_engine"]),
    ("linux", "podman", ["--remote=false"]),
])
async def test_cli_local_only_no_inherited_connection_or_credentials(tmp_path, isolated, monkeypatch,
                                                                     platform, kind, selector):
    manager = sx.SearxngServer({}, data_dir=str(tmp_path))
    monkeypatch.setattr(local, "sys", SimpleNamespace(platform=platform))
    if platform == "win32":
        local.docker_endpoint.return_value = selector[-1]
    runtime = str(tmp_path / kind)
    calls = []

    async def spawn(*cmd, **opts):
        private = Path(opts["cwd"])
        assert private.is_dir() and private != tmp_path and private != Path.cwd()
        assert opts["stdin"] == asyncio.subprocess.DEVNULL
        env = opts["env"]
        expected = {"LANG": "C", "DOCKER_CONFIG": str(private), "HOME": str(private)}
        if platform == "win32":
            expected.update(SystemRoot=isolated["SystemRoot"], WINDIR=isolated["SystemRoot"],
                            TEMP=str(private), TMP=str(private), USERPROFILE=str(private))
        else:
            expected.update(PATH="/usr/bin:/bin", TMPDIR=str(private))
        if kind == "podman":
            auth = private / "auth.json"
            assert auth.read_bytes() == b'{"auths":{}}'
            expected.update(HOME=isolated["HOME"], XDG_RUNTIME_DIR=isolated["XDG_RUNTIME_DIR"],
                            REGISTRY_AUTH_FILE=str(auth))
        assert env == expected
        calls.append((cmd, private))

        async def respond():
            assert private.is_dir()
            return b"fixture\n", b""
        return SimpleNamespace(returncode=0, communicate=respond)

    monkeypatch.setattr(asyncio, "create_subprocess_exec", spawn)
    for args in (["container", "inspect", "--", "fixture"], ["stop", "b" * 64]):
        assert await manager._run_cli(args, runtime=runtime) == (0, "fixture", "")
        cmd, folder = calls[-1]
        assert list(cmd) == [runtime, *selector, *args]
        assert not folder.exists()
    assert len(calls) == 2 and calls[0][1] != calls[1][1]
    assert not Path(isolated["HOME"]).exists()
    assert local.docker_endpoint.call_count == 1


@pytest.mark.asyncio
@pytest.mark.parametrize("platform,kind", [
    ("darwin", "podman"), ("win32", "podman.exe"), ("linux", "unknown"), ("win32", "docker.bat"),
])
async def test_unsupported_cli_does_not_spawn(tmp_path, monkeypatch, isolated, platform, kind):
    manager = sx.SearxngServer({}, data_dir=str(tmp_path))
    monkeypatch.setattr(local, "sys", SimpleNamespace(platform=platform))
    command = AsyncMock(side_effect=AssertionError)
    monkeypatch.setattr(asyncio, "create_subprocess_exec", command)
    for exe in (str(tmp_path / kind), "docker"):
        with pytest.raises(sx.SearxngError, match="(?i)local container runtime"):
            await manager._run_cli(["container", "inspect", "--", "test"], runtime=exe)
    command.assert_not_awaited()


@pytest.mark.asyncio
@pytest.mark.parametrize("failure", [FileNotFoundError, asyncio.CancelledError])
async def test_private_directory_retired_on_interrupted_spawn(tmp_path, monkeypatch, isolated, failure):
    manager = sx.SearxngServer({}, data_dir=str(tmp_path))
    command = AsyncMock(side_effect=failure)
    monkeypatch.setattr(asyncio, "create_subprocess_exec", command)
    with pytest.raises(sx.SearxngError if failure is FileNotFoundError else failure):
        await manager._run_cli(["start", "a" * 64], runtime=str(tmp_path / ("docker.exe" if os.name == "nt" else "docker")))
    command.assert_awaited_once()
    assert not Path(command.await_args.kwargs["cwd"]).exists()


@pytest.mark.parametrize("platform,folder", [("darwin", "run"), ("linux", "desktop")])
def test_docker_uses_system_or_real_per_user_socket_only(monkeypatch, tmp_path, platform, folder):
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setattr(local, "sys", SimpleNamespace(platform=platform))
    system = Path("/var/run/docker.sock")
    personal = tmp_path / ".docker" / folder / "docker.sock"
    with monkeypatch.context() as check:
        check.setattr(Path, "exists", lambda path: path == system)
        assert local.docker_endpoint() == "unix://" + str(system)
        check.setattr(Path, "exists", lambda path: False)
        for mode in (stat.S_IFREG, stat.S_IFLNK, stat.S_IFSOCK):
            check.setattr(Path, "lstat", lambda path: SimpleNamespace(st_mode=mode if path == personal else 0))
            assert local.docker_endpoint() == "unix://" + str(personal if mode == stat.S_IFSOCK else system)
    monkeypatch.setattr(local, "sys", SimpleNamespace(platform="win32"))
    assert local.docker_endpoint() == "npipe:////./pipe/docker_engine"

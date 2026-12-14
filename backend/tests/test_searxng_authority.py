import os
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from tests.test_searxng_controls import review, send, service
from web_search import container_runtime as local
from web_search.searxng import SearxngError


pytestmark = pytest.mark.asyncio


async def start(service):
    service.searxng._wait_healthy.side_effect = [False, True]
    assert (await send(service, **await review(service, "start")))["ok"]
    service.runtime.calls.clear()
    return service.searxng._cid_dir / "docker.cid"


def replace(exe):
    new = exe.with_suffix(".new")
    new.write_bytes(b"other")
    new.chmod(0o700)
    new.replace(exe)


@pytest.mark.parametrize("when", ["before", "during", "after"])
async def test_runtime_replacement_refuses_even_same_path_and_name(service, when):
    manager = service.searxng
    exe = Path(service.runtime.path)
    pending = await review(service, "start")
    if when == "before":
        replace(exe)
    elif when == "during":
        async def swap(*_):
            replace(exe)
            return False
        manager._wait_healthy = swap
    else:
        manager._wait_healthy.side_effect = [False, True]
        assert (await send(service, **pending))["ok"]
        service.runtime.calls.clear()
        pending = await review(service, "stop")
        replace(exe)
    assert not (await send(service, **pending))["ok"]
    assert not (await send(service, **pending))["ok"]
    assert not service.runtime.calls


@pytest.mark.parametrize("kind", ["symlink", "hardlink", "parent", "grandparent", "two", "trailing"])
async def test_reject_linked_ambiguous_or_unbounded_container_receipt(service, kind):
    path = await start(service)
    other = path.parents[2] / "independent"
    if kind in ("symlink", "hardlink", "parent", "grandparent"):
        source = {"parent": path.parent, "grandparent": path.parent.parent}.get(kind, path)
        source.rename(other)
        if kind == "hardlink":
            os.link(other, source)
        else:
            try:
                source.symlink_to(other, target_is_directory=other.is_dir())
            except OSError:
                if os.name != "nt":
                    raise
                pytest.skip("Windows symlink privilege required")
    elif kind == "two":
        (path.parent / "podman.cid").write_bytes(path.read_bytes())
    else:
        path.write_bytes(path.read_bytes() + b" " * 200)
    before = path.read_bytes()
    with pytest.raises(SearxngError):
        await service.searxng.stop()
    assert path.read_bytes() == before
    assert not service.runtime.calls
    assert service.runtime.rows["a" * 64]["State"]["Running"]


async def test_receipt_must_survive_inspection(service):
    path = await start(service)
    manager = service.searxng
    inspect = manager._inspect

    async def swap(*args):
        row = await inspect(*args)
        path.write_bytes(b"b" * 64)
        return row

    manager._inspect = swap
    with pytest.raises(SearxngError):
        await manager.stop()
    assert path.read_bytes() == b"b" * 64
    assert [args[0] for args in service.runtime.calls] == ["container"]


@pytest.mark.parametrize("mode", ["ready", "timeout", "replaced", "late_ready", "unrelated", "pending"])
async def test_timeout_cleanup_is_bound_to_this_launch_and_its_private_record(service, mode):
    manager = service.searxng
    runtime = service.runtime
    path = manager._cid_dir / "docker.cid"
    original = "a" * 64
    other = "b" * 64
    pending = await review(service, "start")
    completed = False

    async def healthy(*_):
        nonlocal completed
        if not path.exists():
            return False
        completed = True
        if mode in ("replaced", "late_ready"):
            runtime.rows[other] = {**runtime.rows[original], "Id": other}
            path.write_text(other)
        return mode in ("ready", "late_ready")

    async def intercept(args, **kwargs):
        code, out, err = await runtime.run(args, **kwargs)
        if args[0] == "run" and mode in ("unrelated", "pending"):
            runtime.rows[original]["Config"]["Labels"]["com.variant1.launch"] = "different"
            if mode == "pending":
                raise SearxngError("unconfirmed")
        return code, out, err

    manager._run_cli = intercept
    manager._wait_healthy = healthy
    receipt = await send(service, **pending)
    assert receipt["ok"] is (mode == "ready")
    assert manager.ready is (mode == "ready")
    assert completed is (mode not in ("unrelated", "pending"))
    assert sum(call[0] == "run" for call in runtime.calls) == 1
    if mode in ("unrelated", "pending"):
        with pytest.raises(SearxngError):
            await manager.stop()
        with pytest.raises(SearxngError):
            await manager.start(force=True)
        assert sum(call[0] == "run" for call in runtime.calls) == 1
    if mode in ("replaced", "late_ready"):
        with pytest.raises(SearxngError):
            await manager.stop()
        assert runtime.rows[other]["State"]["Running"]
    assert [call for call in runtime.calls if call[0] == "stop"] == (
        [["stop", original]] if mode == "timeout" else []
    )


async def test_discovery_ignores_user_path_and_unsupported_remote_engines(tmp_path, monkeypatch):
    ambient = tmp_path / "custom"
    ambient.mkdir()
    for name in ("docker", "podman", "docker.exe", "docker.bat"):
        path = ambient / name
        path.write_bytes(b"inert")
        path.chmod(0o700)
    monkeypatch.setenv("PATH", str(ambient))

    def fixture_location(path, strict):
        assert strict
        assert path.parent != ambient
        return ambient / path.name

    monkeypatch.setattr(Path, "resolve", fixture_location)
    for platform in ("linux", "darwin", "win32"):
        monkeypatch.setattr(local, "sys", SimpleNamespace(platform=platform))
        assert list(local._candidates()) == (["docker", "podman"] if platform == "linux" else ["docker"])
        assert not local.Inventory().path()


async def test_fresh_runtime_requires_restart_and_cannot_redirect_cleanup(service, monkeypatch, tmp_path):
    await start(service)
    alternate = tmp_path / "different" / Path(service.runtime.path).name
    alternate.parent.mkdir()
    alternate.write_bytes(b"inert")
    alternate.chmod(0o700)
    monkeypatch.setattr(local, "_paths", lambda _: [str(alternate)])
    manager = service.searxng
    assert manager.runtime_path() == service.runtime.path
    Path(service.runtime.path).unlink()
    assert manager.runtime_path() is None
    command = AsyncMock(side_effect=AssertionError)
    monkeypatch.setattr("asyncio.create_subprocess_exec", command)
    with pytest.raises(SearxngError):
        await manager.stop()
    assert not service.runtime.calls
    command.assert_not_awaited()

import os
from pathlib import Path
import sys
from types import SimpleNamespace

import pytest

from kernel_runtime import manager as kernel


SELECTOR = "VARIANT1_RUST_KERNEL_SUPERVISOR"


def host(root, **options):
    return kernel.KernelRuntimeManager(
        registry=None, broker=None, artifact_store=None, root=str(root / "kernels"),
        instance_id="launch-test", app_root=str(root), **options,
    )


@pytest.mark.parametrize("setting", ["", "relative", "missing", "directory", "not-executable"])
def test_bad_opt_in_fails_before_storage_ownership(tmp_path, monkeypatch, setting):
    path = tmp_path / "bad"
    if setting == "directory":
        path.mkdir()
    elif setting == "not-executable":
        path.touch()
    value = setting if setting in ("", "relative") else str(path)
    monkeypatch.setenv(SELECTOR, value)
    with pytest.raises(kernel.KernelUnavailable, match=SELECTOR):
        host(tmp_path / "host")
    assert not (tmp_path / "host").exists()


async def test_default_launch_ignores_later_environment_changes(tmp_path, monkeypatch):
    monkeypatch.delenv(SELECTOR, raising=False)
    manager = host(tmp_path)
    try:
        monkeypatch.setenv(SELECTOR, sys.executable)
        command = manager.worker_command()
        assert command == [sys.executable, str(Path(kernel.__file__).with_name("worker_main.py"))]
        assert manager.supervise_worker(command) == command
    finally:
        await manager.shutdown()


async def test_windows_limits_count_both_launcher_and_worker(tmp_path, monkeypatch):
    monkeypatch.setattr(kernel, "sys", SimpleNamespace(platform="win32"))
    monkeypatch.delenv(SELECTOR, raising=False)
    one_slot = kernel.KernelLimits(max_processes=1)
    direct = host(tmp_path / "direct", limits=one_slot)
    await direct.shutdown()
    batch = tmp_path / "launcher.cmd"
    batch.touch(mode=0o755)
    monkeypatch.setenv(SELECTOR, str(batch))
    with pytest.raises(kernel.KernelUnavailable, match="executable"):
        host(tmp_path / "batch")
    binary = tmp_path / "supervisor.exe"
    binary.touch(mode=0o755)
    monkeypatch.setenv(SELECTOR, str(binary))
    with pytest.raises(kernel.KernelUnavailable, match="max_processes=1"):
        host(tmp_path / "restricted", limits=one_slot)
    assert not (tmp_path / "restricted").exists()
    for limit in (0, 2):
        manager = host(tmp_path / str(limit), limits=kernel.KernelLimits(max_processes=limit))
        try:
            assert manager.limits.max_processes == limit
            assert manager.kernel_supervisor == str(binary.resolve())
        finally:
            await manager.shutdown()


@pytest.mark.parametrize("mode", ["source", "configured", "packaged"])
async def test_selection_is_fixed_and_preserves_worker_args(tmp_path, monkeypatch, mode):
    binary = tmp_path / "supervisor Ω.exe"
    binary.touch(mode=0o755)
    worker = tmp_path / "worker with spaces.exe"
    worker.touch()
    monkeypatch.setenv(SELECTOR, str(binary))
    configured = str(worker) if mode == "configured" else ""
    if mode == "packaged":
        monkeypatch.setattr(kernel, "sys", SimpleNamespace(frozen=True, platform=sys.platform))
        monkeypatch.setattr(kernel, "packaged_kernel_executable", lambda: str(worker))
    manager = host(tmp_path, worker_executable=configured)
    try:
        monkeypatch.delenv(SELECTOR)
        command = manager.worker_command()
        expected = [str(worker)] if mode != "source" else [
            sys.executable, str(Path(kernel.__file__).with_name("worker_main.py")),
        ]
        assert command == expected
        assert manager.worker_executable == configured
        assert manager.supervise_worker(command) == [str(binary.resolve()), "--", *expected]
        assert command == expected
        if mode != "source":
            worker.unlink()
            with pytest.raises(kernel.KernelUnavailable, match="Variant1Kernel"):
                manager.worker_command()
    finally:
        await manager.shutdown()


@pytest.mark.skipif(os.name == "nt", reason="Unprivileged symlink creation varies on Windows")
async def test_supervisor_symlink_target_is_resolved_once(tmp_path, monkeypatch):
    alias = tmp_path / "supervisor"
    alias.symlink_to(sys.executable)
    monkeypatch.setenv(SELECTOR, str(alias))
    manager = host(tmp_path)
    try:
        alias.unlink()
        alias.symlink_to(tmp_path / "other")
        assert manager.supervise_worker(["worker"])[0] == os.path.realpath(sys.executable)
    finally:
        await manager.shutdown()

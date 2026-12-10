import asyncio
from pathlib import Path

import pytest

from browser_fabric.provisioning import (
    BrowserProvisionError,
    _chromium_executables,
    chromium_installed,
    ensure_chromium_runtime,
)


def _complete(root: Path) -> None:
    for executable in _chromium_executables():
        path = root / executable
        path.parent.mkdir(parents=True, exist_ok=True)
        path.touch()
        path.chmod(0o755)
        (root / executable.parts[0] / "INSTALLATION_COMPLETE").touch()


def test_chromium_runtime_requires_full_and_headless_install_markers(tmp_path):
    assert chromium_installed(str(tmp_path)) is False
    for stale in ("chromium-100", "chromium_headless_shell-100"):
        (tmp_path / stale).mkdir()
        (tmp_path / stale / "INSTALLATION_COMPLETE").touch()
    assert chromium_installed(str(tmp_path)) is False
    _complete(tmp_path)
    assert chromium_installed(str(tmp_path)) is True
    (tmp_path / _chromium_executables()[1]).unlink()
    assert chromium_installed(str(tmp_path)) is False


@pytest.mark.asyncio
async def test_damaged_cache_is_repaired_once_for_concurrent_launches(tmp_path, monkeypatch):
    monkeypatch.setenv("PLAYWRIGHT_BROWSERS_PATH", str(tmp_path))
    _complete(tmp_path)
    (tmp_path / _chromium_executables()[0]).unlink()
    calls = []

    class Process:
        returncode = 0

        async def communicate(self):
            await asyncio.sleep(0)
            _complete(tmp_path)
            return b"", None

    async def create(*args, **kwargs):
        calls.append(args)
        return Process()

    results = await asyncio.gather(*(
        ensure_chromium_runtime(str(tmp_path), process_factory=create) for _ in range(2)
    ))
    assert results == [tmp_path, tmp_path]
    assert len(calls) == 1
    assert calls[0][-3:] == ("install", "--force", "chromium")
    assert chromium_installed(str(tmp_path))


@pytest.mark.asyncio
async def test_first_use_installs_the_pinned_playwright_chromium(tmp_path, monkeypatch):
    monkeypatch.setenv("PLAYWRIGHT_BROWSERS_PATH", str(tmp_path))
    calls = []

    class Process:
        returncode = 0

        async def communicate(self):
            _complete(tmp_path)
            return b"installed", None

    async def create(*args, **kwargs):
        calls.append((args, kwargs))
        return Process()

    installed = await ensure_chromium_runtime(
        str(tmp_path), timeout_s=2, process_factory=create,
    )

    assert installed == tmp_path.resolve()
    args, kwargs = calls[0]
    assert args[-2:] == ("install", "chromium")
    assert kwargs["env"]["PLAYWRIGHT_BROWSERS_PATH"] == str(tmp_path.resolve())


@pytest.mark.asyncio
async def test_first_use_failure_is_clear_and_retryable(tmp_path, monkeypatch):
    monkeypatch.setenv("PLAYWRIGHT_BROWSERS_PATH", str(tmp_path))
    class Process:
        returncode = 7

        async def communicate(self):
            return b"network unavailable", None

    async def create(*_args, **_kwargs):
        return Process()

    with pytest.raises(BrowserProvisionError, match="network unavailable"):
        await ensure_chromium_runtime(
            str(tmp_path), timeout_s=2, process_factory=create,
        )
    assert chromium_installed(str(tmp_path)) is False

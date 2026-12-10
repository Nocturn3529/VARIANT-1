"""First-use Playwright Chromium provisioning into VARIANT-1's user data."""

from __future__ import annotations

import asyncio
from functools import lru_cache
import json
import os
import subprocess
import sys
from pathlib import Path
from typing import Any, Callable


class BrowserProvisionError(RuntimeError):
    pass


def runtime_root(value: str | None = None) -> Path:
    raw = str(value or os.environ.get("PLAYWRIGHT_BROWSERS_PATH") or "").strip()
    if not raw:
        data = str(os.environ.get("VARIANT1_DATA_DIR") or "").strip()
        if not data:
            raise BrowserProvisionError("VARIANT1_DATA_DIR is required for browser provisioning")
        raw = os.path.join(data, "runtimes", "playwright")
    return Path(raw).expanduser().resolve()


@lru_cache(maxsize=1)
def _chromium_executables() -> tuple[Path, ...]:
    """Ask the installed driver's registry for this platform's revision and layout."""
    script = """
        const {registry, registryDirectory} = require(process.argv[1]).registry;
        const {relative} = require('node:path');
        const paths = ['chromium', 'chromium-headless-shell'].map(name =>
            relative(registryDirectory, registry.findExecutable(name).executablePath()));
        console.log(JSON.stringify(paths));
    """
    try:
        from playwright._impl._driver import compute_driver_executable

        driver, cli = compute_driver_executable()
        bundle = Path(cli).parent / "lib" / "coreBundle.js"
        result = subprocess.run(
            [driver, "-e", script, str(bundle)], capture_output=True, text=True,
            timeout=15, check=True, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        return tuple(Path(name) for name in json.loads(result.stdout))
    except (ImportError, OSError, ValueError, subprocess.SubprocessError) as exc:
        raise BrowserProvisionError("Could not resolve the installed Playwright browser paths") from exc


def _browser_status(root: Path) -> tuple[bool, bool]:
    complete = True
    repair = False
    for executable in _chromium_executables():
        marked = (root / executable.parts[0] / "INSTALLATION_COMPLETE").is_file()
        path = root / executable
        usable = path.is_file() and os.access(path, os.X_OK)
        complete = complete and marked and usable
        repair = repair or (marked and not usable)
    return complete, repair


def chromium_installed(value: str | None = None) -> bool:
    return _browser_status(runtime_root(value))[0]


def runtime_status(value: str | None = None) -> dict[str, Any]:
    root = runtime_root(value)
    installed = chromium_installed(str(root))
    return {
        "installed": installed,
        "path": str(root),
        "provisioning": not installed,
    }


async def _install(
    root: Path,
    *,
    timeout_s: float,
    process_factory: Callable[..., Any] | None,
) -> Path:
    installed, repair = await asyncio.to_thread(_browser_status, root)
    if installed:
        return root
    try:
        from playwright._impl._driver import compute_driver_executable, get_driver_env
    except ImportError as exc:
        raise BrowserProvisionError("Playwright driver is not installed") from exc

    root.mkdir(parents=True, exist_ok=True)
    driver, cli = compute_driver_executable()
    env = get_driver_env()
    env["PLAYWRIGHT_BROWSERS_PATH"] = str(root)
    create = process_factory or asyncio.create_subprocess_exec
    flags = 0x08000000 if sys.platform.startswith("win") else 0
    try:
        proc = await create(
            driver,
            cli,
            "install",
            *(["--force"] if repair else []),
            "chromium",
            env=env,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.STDOUT,
            creationflags=flags,
        )
        try:
            output, _ = await asyncio.wait_for(proc.communicate(), timeout=timeout_s)
        except asyncio.TimeoutError as exc:
            proc.kill()
            await proc.wait()
            raise BrowserProvisionError("Chromium first-use download timed out") from exc
    except BrowserProvisionError:
        raise
    except Exception as exc:
        raise BrowserProvisionError(f"could not start Chromium installer: {exc}") from exc

    text = bytes(output or b"").decode("utf-8", errors="replace").strip()
    if proc.returncode != 0:
        detail = " ".join(text.split())[-1200:]
        raise BrowserProvisionError(
            f"Chromium first-use download failed ({proc.returncode})"
            + (f": {detail}" if detail else "")
        )
    if not chromium_installed(str(root)):
        raise BrowserProvisionError("Chromium installer completed without a usable runtime")
    return root


_install_tasks: dict[tuple[asyncio.AbstractEventLoop, Path], asyncio.Task] = {}


async def ensure_chromium_runtime(
    value: str | None = None,
    *,
    timeout_s: float = 1800.0,
    process_factory: Callable[..., Any] | None = None,
) -> Path:
    root = runtime_root(value)
    loop = asyncio.get_running_loop()
    key = (loop, root)
    task = _install_tasks.get(key)
    if task is None or task.done():
        task = loop.create_task(
            _install(root, timeout_s=timeout_s, process_factory=process_factory)
        )
        _install_tasks[key] = task

        def cleanup(done: asyncio.Task) -> None:
            if _install_tasks.get(key) is done:
                _install_tasks.pop(key, None)
            try:
                done.exception()
            except (asyncio.CancelledError, Exception):
                pass

        task.add_done_callback(cleanup)
    directory = await asyncio.shield(task)
    os.environ["PLAYWRIGHT_BROWSERS_PATH"] = str(directory)
    return directory


__all__ = [
    "BrowserProvisionError",
    "chromium_installed",
    "ensure_chromium_runtime",
    "runtime_root",
    "runtime_status",
]

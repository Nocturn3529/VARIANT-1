from __future__ import annotations

import os
from pathlib import Path
import stat
import sys


def docker_endpoint() -> str:
    if sys.platform == "win32":
        return "npipe:////./pipe/docker_engine"
    system = Path("/var/run/docker.sock")
    home = os.environ.get("HOME", "")
    if not system.exists() and os.path.isabs(home):
        directory = "run" if sys.platform == "darwin" else "desktop"
        candidate = Path(home) / ".docker" / directory / "docker.sock"
        try:
            if stat.S_ISSOCK(candidate.lstat().st_mode):
                return "unix://" + str(candidate)
        except OSError:
            pass
    return "unix://" + str(system)


def command(runtime: str, private: str, endpoint: str) -> tuple[list[str], dict[str, str]]:
    if not os.path.isabs(runtime):
        raise ValueError
    env = {"LANG": "C", "HOME": private, "DOCKER_CONFIG": private}
    if sys.platform == "win32":
        root = os.environ.get("SystemRoot", "")
        if not os.path.isabs(root):
            raise ValueError
        env.update(SystemRoot=root, WINDIR=root, TEMP=private, TMP=private, USERPROFILE=private)
    else:
        env.update(PATH="/usr/bin:/bin", TMPDIR=private)
    name = os.path.basename(runtime).lower()
    if name == ("docker.exe" if sys.platform == "win32" else "docker"):
        return [runtime, "--host", endpoint], env
    if name != "podman" or sys.platform != "linux":
        raise ValueError
    for key in ("HOME", "XDG_RUNTIME_DIR"):
        value = os.environ.get(key, "")
        if os.path.isabs(value):
            env[key] = value
    auth = Path(private) / "auth.json"
    auth.write_bytes(b'{"auths":{}}')
    env["REGISTRY_AUTH_FILE"] = str(auth)
    return [runtime, "--remote=false"], env


def _paths(kind: str):
    if sys.platform == "win32":
        roots = [Path(r"C:\Program Files\Docker\Docker\resources\bin")]
        allowed = roots
        name = kind + ".exe"
    else:
        roots = [Path(root) for root in (
            "/Applications/Docker.app/Contents/Resources/bin", "/usr/bin",
            "/usr/local/bin", "/opt/homebrew/bin",
        )]
        allowed = [*roots, Path("/usr/local/Cellar"), Path("/opt/homebrew/Cellar")]
        name = kind
    for root in roots:
        try:
            path = (root / name).resolve(strict=True)
        except (OSError, RuntimeError):
            continue
        if path.name.lower() == name and any(path.is_relative_to(parent) for parent in allowed):
            yield str(path)


def _stamp(path: str):
    try:
        info = os.lstat(path)
    except OSError:
        return None
    if (not stat.S_ISREG(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400
            or (os.name != "nt" and (not info.st_mode & 0o111 or info.st_mode & 0o002))):
        return None
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns


def _candidates():
    yield "docker"
    if sys.platform == "linux":
        yield "podman"


class Inventory:
    def __init__(self):
        self._entries = {}
        for kind in _candidates():
            for path in _paths(kind):
                stamp = _stamp(path)
                if stamp is not None:
                    self._entries[kind] = (path, stamp)
                    break
        self.endpoint = docker_endpoint() if "docker" in self._entries else ""

    def path(self, kind: str | None = None) -> str | None:
        if kind is None:
            kind = next(iter(self._entries), None)
        if kind not in self._entries:
            return None
        path, stamp = self._entries[kind]
        return path if _stamp(path) == stamp else None

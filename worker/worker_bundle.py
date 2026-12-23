from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path, PureWindowsPath
import platform
import secrets
import stat
import subprocess
import sys
import tempfile


_READINESS = {
    "python": "3.13.15",
    "protocol": "variant1.repl-protocol.v1",
    "roles": ["repl", "mutation", "extension", "install", "speech"],
    "profiles": ["core.v1", "data.v1"],
}
_PACKAGES = ("psutil", "duckdb", "matplotlib", "numpy", "pandas", "plotly",
             "pyarrow", "safetensors", "pip", "edge-tts")
_PROBE_TIMEOUT_S = 120
_PROBE_OUTPUT_BYTES = 4096
_PHASES = ("identity", "profiles", "dependencies", "data", "roles")


def _line(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode() + b"\n"


def _mode(path):
    info = path.lstat()
    if (getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
            and not stat.S_ISLNK(info.st_mode)):
        raise RuntimeError("Unexpected worker reparse point")
    return info.st_mode


def source_identity(worker_root):
    sources = (worker_root / "worker_sources.txt").read_text(encoding="utf-8").splitlines()
    if not sources or len(set(sources)) != len(sources):
        raise RuntimeError("Missing or duplicate worker sources")
    digest = hashlib.sha256()
    for name in sources:
        if (not name or "\\" in name or PureWindowsPath(name).anchor
                or any(part in {"", ".", ".."} for part in name.split("/"))):
            raise RuntimeError("Invalid worker source name")
        source = worker_root / name
        if not stat.S_ISREG(_mode(source)) or not source.resolve(strict=True).is_relative_to(worker_root):
            raise RuntimeError("Invalid worker source")
        data = source.read_bytes().replace(b"\r\n", b"\n")
        digest.update(name.encode() + b"\0" + hashlib.sha256(data).hexdigest().encode() + b"\n")
    version = json.loads((worker_root.parent / "package.json").read_text(encoding="utf-8"))["version"]
    if not isinstance(version, str) or not version:
        raise RuntimeError("Missing worker version")
    return {"version": version, "contract_sha256": digest.hexdigest()}


def _file_digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest(), os.fstat(stream.fileno()).st_size


def _link(path, root):
    target = os.readlink(path).replace(os.sep, "/")
    if not target or PureWindowsPath(target).anchor or "\\" in target:
        raise RuntimeError("Invalid worker link")
    depth = len(path.parent.relative_to(root).parts)
    for part in target.split("/"):
        if part == "..":
            depth -= 1
        elif part not in {"", "."}:
            depth += 1
        if depth < 0:
            raise RuntimeError("Worker link escapes bundle")
    if not path.resolve(strict=True).is_relative_to(root):
        raise RuntimeError("Worker link escapes bundle")
    return target


def _contents(executable):
    root = executable.parent / "_internal"
    if not stat.S_ISREG(_mode(executable)) or not stat.S_ISDIR(_mode(root)):
        raise RuntimeError("Invalid worker layout")
    rows = []
    size = 0
    pending = [root]
    while pending:
        for path in pending.pop().iterdir():
            mode = _mode(path)
            name = path.relative_to(root).as_posix()
            if "\\" in name:
                raise RuntimeError("Invalid worker path")
            if stat.S_ISDIR(mode):
                pending.append(path)
                kind, value = "d", ""
            elif stat.S_ISREG(mode):
                value, length = _file_digest(path)
                size += length
                kind = "f"
            elif stat.S_ISLNK(mode):
                kind, value = "l", _link(path, root)
            else:
                raise RuntimeError("Unsupported worker entry")
            rows.append((name.encode(), kind.encode(), value.encode()))
    if not rows or not size:
        raise RuntimeError("Empty worker runtime")
    digest = hashlib.sha256()
    for name, kind, value in sorted(rows):
        digest.update(kind + b"\0" + name + b"\0" + value + b"\0")
    return {
        "executable_sha256": _file_digest(executable)[0],
        "runtime_sha256": digest.hexdigest(),
        "entries": len(rows),
        "bytes": size,
    }


def _versions(worker_root):
    versions = {}
    for line in (worker_root / "requirements-worker-build.lock").read_text(encoding="utf-8").splitlines():
        name, _, version = line.partition("==")
        if name in _PACKAGES:
            if name in versions or not version:
                raise RuntimeError("Invalid worker package pin")
            versions[name] = version
    if versions.keys() != set(_PACKAGES):
        raise RuntimeError("Missing worker package pin")
    return versions


def _environment(path, token):
    env = {
        "PATH": "/usr/bin:/bin", "HOME": str(path), "TMPDIR": str(path),
        "TEMP": str(path), "TMP": str(path), "XDG_CACHE_HOME": str(path),
        "MPLCONFIGDIR": str(path / "matplotlib"), "MPLBACKEND": "Agg", "MPL_IGNORE_SYSTEM_FONTS": "1",
        "PIP_NO_INDEX": "1", "PIP_DISABLE_PIP_VERSION_CHECK": "1", "PYTHONNOUSERSITE": "1",
        "OMP_NUM_THREADS": "1", "OPENBLAS_NUM_THREADS": "1", "VECLIB_MAXIMUM_THREADS": "1",
        "VARIANT1_KERNEL_GATE_FILE": str(path / "gate"), "VARIANT1_KERNEL_GATE_TOKEN": token,
        "VARIANT1_KERNEL_GATE_TIMEOUT_S": "30",
    }
    if sys.platform == "win32":
        windows = os.environ["SystemRoot"]
        env.update(SystemRoot=windows, WINDIR=windows, PATH=str(Path(windows) / "System32"),
                   USERPROFILE=str(path), APPDATA=str(path), LOCALAPPDATA=str(path))
    return env


def _probe(executable, versions):
    with tempfile.TemporaryDirectory(prefix="worker-readiness-") as directory:
        path = Path(directory).resolve(strict=True)
        token = secrets.token_hex(32)
        env = _environment(path, token)
        with subprocess.Popen(
            [str(executable), "--worker-readiness"], cwd=path, env=env,
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        ) as worker:
            try:
                (path / "gate").write_text(token, encoding="utf-8")
                code = worker.wait(timeout=_PROBE_TIMEOUT_S)
            except subprocess.TimeoutExpired:
                worker.kill()
                raise RuntimeError("Worker readiness timed out") from None
            except BaseException:
                worker.kill()
                raise
            report = worker.stdout.read(_PROBE_OUTPUT_BYTES + 1).replace(b"\r\n", b"\n")
    if code or report != _line({**_READINESS, "packages": versions}):
        for phase in _PHASES:
            if report == f"failed {phase}\n".encode():
                raise RuntimeError(f"Worker readiness failed during {phase}")
        raise RuntimeError("Worker readiness failed or incompatible")


def publish(directory, worker_root, source):
    if not stat.S_ISDIR(_mode(directory)):
        raise RuntimeError("Invalid worker directory")
    directory = directory.resolve(strict=True)
    manifest = directory / "variant1-worker.json"
    manifest.unlink(missing_ok=True)
    arch = {
        "arm64": "aarch64", "aarch64": "aarch64", "amd64": "x86_64", "x86_64": "x86_64",
    }.get(platform.machine().lower())
    if sys.platform not in {"darwin", "win32", "linux"} or not arch:
        raise RuntimeError("Unsupported worker target")
    executable = directory / ("variant1-worker.exe" if sys.platform == "win32" else "variant1-worker")
    content = _contents(executable)
    _probe(executable, _versions(worker_root))
    if source_identity(worker_root) != source or _contents(executable) != content:
        raise RuntimeError("Worker inputs changed during freeze")
    document = {
        "schema": "variant1.worker-bundle.v1", "platform": sys.platform, "arch": arch,
        **_READINESS, **source, **content,
    }
    stream = tempfile.NamedTemporaryFile(dir=directory, delete=False)
    stage = Path(stream.name)
    try:
        with stream:
            stream.write(_line(document))
            stream.flush()
            os.fsync(stream.fileno())
        stage.replace(manifest)
    finally:
        stage.unlink(missing_ok=True)

"""Native source launch uses the agent worker independently of the web server."""

import json
import os
import shutil
import subprocess
import venv
from importlib.metadata import distribution
from pathlib import Path

import psutil
import pytest
from packaging.requirements import Requirement

from tests import test_rust_host as hosts

pytestmark = pytest.mark.skipif(not hosts.BINARY, reason="requires the Rust host executable")


def worker_environment(backend, env):
    venv.EnvBuilder(symlinks=True, with_pip=False).create(env)
    python = env / "bin/python"
    site = Path(subprocess.check_output(
        [python, "-I", "-B", "-c", "import sysconfig; print(sysconfig.get_path('purelib'))"],
        text=True,
    ).strip())
    assert site.resolve().is_relative_to(env.resolve())
    required = (backend / "requirements-native-source.txt").read_text(encoding="utf-8")
    for raw in required.splitlines():
        line = raw.partition("#")[0].strip()
        if not line or line.startswith("-c "):
            continue
        requirement = Requirement(line)
        if requirement.marker and not requirement.marker.evaluate():
            continue
        dist = distribution(requirement.name)
        assert dist.files
        for name in {file.parts[0] for file in dist.files}:
            if name in {"..", "__pycache__"}:
                continue
            assert Path(name).name == name and not name.startswith(".") and not name.endswith(".pth")
            source = Path(dist.locate_file(name))
            target = site / name
            if name == "psutil":
                shutil.copytree(source, target, ignore=shutil.ignore_patterns("__pycache__"))
            else:
                target.symlink_to(source, target_is_directory=source.is_dir())
    root = env.parents[1]
    probe = backend.parent / "rust/dev-launcher/src/worker.py"

    def run(code):
        return subprocess.run(
            [python, "-I", "-B", "-c", code, str(env.parent)], cwd=root, check=True,
            env={"HOME": str(root), "PATH": str(python.parent), "TMPDIR": str(root)},
            capture_output=True, timeout=60,
        ).stdout.strip()

    run(
        "from importlib.util import find_spec\n"
        "for module in ('fastapi', 'starlette', 'uvicorn', 'websockets', 'pip', 'playwright'):\n"
        "    assert find_spec(module) is None, module"
    )
    assert run(probe.read_text(encoding="utf-8")) == b"variant1.repl-protocol.v1"


def source(tmp_path, *, minimal=False, interpreter=True):
    root = tmp_path / "worker only 東京"
    original = hosts.ROOT / "backend"
    for raw in (original / "worker_sources.txt").read_text(encoding="utf-8").splitlines():
        name = raw.strip()
        if not name or name.startswith("#"):
            continue
        assert not Path(name).is_absolute() and ".." not in Path(name).parts
        target = root / "backend" / name
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(original / name, target)
    (root / "config").mkdir()
    shutil.copyfile(hosts.ROOT / "config/llm_config.default.json", root / "config/llm_config.default.json")
    if not interpreter:
        return root
    venv = root / "backend/.venv"
    if os.name == "nt":
        (venv / "Scripts").mkdir(parents=True)
        shutil.copyfile(original / ".venv/Scripts/python.exe", venv / "Scripts/python.exe")
        shutil.copyfile(original / ".venv/pyvenv.cfg", venv / "pyvenv.cfg")
    elif minimal:
        worker_environment(original, venv)
    else:
        venv.symlink_to(original / ".venv", target_is_directory=True)
    assert not (root / "backend/server.py").exists()
    return root


@pytest.mark.skipif(os.name != "nt", reason="Windows extended-length paths")
def test_source_probe_matches_extended_backend_to_the_exact_environment(tmp_path):
    backend = hosts.ROOT / "backend"
    probe = (hosts.ROOT / "rust/dev-launcher/src/worker.py").read_text(encoding="utf-8")
    python = backend / ".venv/Scripts/python.exe"
    env = {key: os.environ[key] for key in ("SYSTEMROOT", "WINDIR", "PATH") if key in os.environ}
    for key in ("HOME", "USERPROFILE", "TMP", "TEMP", "MPLCONFIGDIR"):
        env[key] = str(tmp_path)
    env["MPLBACKEND"] = "Agg"

    def check(directory):
        path = str(directory.resolve(strict=True))
        if not path.startswith("\\\\?\\"):
            path = "\\\\?\\" + path
        return subprocess.run(
            [python, "-I", "-B", "-c", probe, path, "--check"],
            cwd=tmp_path, env=env, capture_output=True, timeout=60,
        )

    healthy = check(backend)
    assert healthy.returncode == 0 and healthy.stdout.strip() == b"variant1.repl-protocol.v1"
    foreign = source(tmp_path) / "backend"
    assert not (backend / ".venv").samefile(foreign / ".venv")
    rejected = check(foreign)
    assert rejected.returncode == 1 and not rejected.stdout


@pytest.mark.skipif(os.name == "nt", reason="The minimal worker fixture uses Unix links")
def test_explicit_source_check_imports_the_pinned_data_packages(tmp_path):
    backend = source(tmp_path, minimal=True) / "backend"
    python = backend / ".venv/bin/python"
    probe = (hosts.ROOT / "rust/dev-launcher/src/worker.py").read_text(encoding="utf-8")

    def check(*args):
        return subprocess.run(
            [python, "-I", "-B", "-c", probe, backend, *args],
            cwd=tmp_path, capture_output=True, timeout=60,
            env={"HOME": str(tmp_path), "PATH": str(python.parent), "TMPDIR": str(tmp_path),
                 "MPLCONFIGDIR": str(tmp_path), "MPLBACKEND": "Agg"},
        )

    healthy = check("--check")
    assert healthy.returncode == 0 and healthy.stdout.strip() == b"variant1.repl-protocol.v1"
    for invalid in ['raise ImportError("private import failure")', '__version__ = "wrong"', 'pass']:
        (backend / "safetensors.py").write_text(invalid, encoding="utf-8")
        assert check().returncode == 0
        rejected = check("--check")
        assert rejected.returncode == 1 and not rejected.stdout
        assert b"private import failure" not in rejected.stderr


@pytest.mark.parametrize("mode", ["native", "native-trial"])
def test_source_host_opens_without_python_server(tmp_path, monkeypatch, mode):
    root = source(tmp_path, minimal=mode == "native")
    monkeypatch.setattr(hosts, "ROOT", root)
    if os.name != "nt" and mode == "native":
        monkeypatch.setenv("PATH", str(root / "backend/.venv/bin"))
    profile = tmp_path / "profile"
    profile.mkdir()
    with hosts.loopback_provider(profile) as provider, hosts.running(profile, mode=mode) as host, host.ws() as ws:
        sid = hosts.native_session(ws)
        assert sid and not psutil.Process(host.proc.pid).children()
        if os.name != "nt" and mode == "native":
            provider.tool = {"code": "print(6 * 7)"}
            hosts.submit(ws, sid, "cell", "Calculate the product.")
            hosts.finish(ws, sid, "cell")
            assert json.loads(provider.calls[-1]["messages"][-1]["content"])["text"].strip() == "42"
        host.shutdown()
    assert not (root / "backend/server.py").exists()


@pytest.mark.parametrize("empty", [False, True])
@pytest.mark.parametrize("mode,missing", [
    ("adapter", "server.py"),
    ("native", "kernel_runtime/worker_main.py"),
    ("native-trial", "kernel_runtime/mutation_worker.py"),
])
def test_unavailable_entrypoint_fails_before_opening_a_profile(tmp_path, mode, missing, empty):
    root = source(tmp_path)
    if mode != "adapter":
        (root / "backend" / missing).unlink()
        (root / "backend/server.py").write_text("raise AssertionError", encoding="utf-8")
    if empty:
        (root / "backend" / missing).touch()
    assert_refused(tmp_path, root, mode, "provide the checkout")


@pytest.mark.parametrize("mode", ["native", "native-trial", "adapter"])
@pytest.mark.parametrize("kind", ["missing", "directory", "empty"] + (["nonexecutable"] if os.name == "posix" else []))
def test_unavailable_interpreter_fails_before_opening_a_profile(tmp_path, mode, kind):
    root = source(tmp_path, interpreter=False)
    (root / "backend/server.py").write_text("raise AssertionError", encoding="utf-8")
    exe = root / "backend/.venv" / ("Scripts/python.exe" if os.name == "nt" else "bin/python")
    exe.parent.mkdir(parents=True)
    if kind == "directory":
        exe.mkdir()
    elif kind == "empty":
        exe.touch(mode=0o700)
    elif kind == "nonexecutable":
        exe.write_bytes(b"inert")
        exe.chmod(0o600)
    assert_refused(tmp_path, root, mode, "backend/.venv")


def assert_refused(tmp_path, root, mode, reason):
    profile = tmp_path / "profile"
    profile.mkdir()
    env = hosts.environment(profile, os.getpid())
    env["VARIANT1_RUST_HOST_MODE"] = mode
    if mode == "native-trial":
        home = tmp_path / "home"
        home.mkdir()
        env.update(HOME=str(home), USERPROFILE=str(home), APPDATA=str(home / "Roaming"),
                   LOCALAPPDATA=str(home / "Local"), XDG_CONFIG_HOME=str(home / "preferences"))

    def snapshot():
        return {p.relative_to(profile): p.read_bytes() if p.is_file() else None for p in profile.rglob("*")}

    before = snapshot()
    result = subprocess.run(
        [hosts.BINARY, "--app-root", root, "--port-file", profile / "backend.json"],
        env=env, cwd=profile, capture_output=True, text=True, timeout=10,
    )
    assert result.returncode and reason in result.stderr
    assert snapshot() == before

@pytest.mark.parametrize("selector", ["clean", "PYTHONHOME", "paths", "mac-launcher"])
def test_adapter_interpreter_uses_the_checkout(tmp_path, selector):
    root = source(tmp_path)
    profile = tmp_path / "profile"
    profile.mkdir()
    env = hosts.environment(profile, os.getpid())
    env["VARIANT1_RUST_HOST_MODE"] = "adapter"
    other = str(tmp_path / "unrelated environment")
    if selector == "PYTHONHOME":
        env["PYTHONHOME"] = other
    elif selector == "paths":
        env.update(PYTHONPATH=other, PYTHONSAFEPATH="1")
    elif selector == "mac-launcher":
        env.update(PYTHONEXECUTABLE=other, __PYVENV_LAUNCHER__=other)
    script = root / "backend/server.py"
    script.write_text("""
import os
import sys
from pathlib import Path

assert sys.stdin.buffer.readline()
assert sys.argv[1:] == ["--host-adapter"]
directory = Path(__file__).resolve().parent
assert Path(sys.prefix).samefile(directory / ".venv")
assert Path(sys.path[0]).samefile(directory)
assert not {"PYTHONHOME", "PYTHONPATH", "PYTHONSAFEPATH",
            "PYTHONEXECUTABLE", "__PYVENV_LAUNCHER__"}.intersection(os.environ)
(directory / "checked").write_bytes(b"ok")
""", encoding="utf-8")
    result = subprocess.run(
        [hosts.BINARY, "--app-root", root, "--port-file", profile / "backend.json"],
        env=env, cwd=profile, capture_output=True, timeout=12,
    )
    assert result.returncode != 0
    assert not (profile / "backend.json").exists()
    assert (script.parent / "checked").read_bytes() == b"ok"

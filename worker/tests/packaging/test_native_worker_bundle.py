import hashlib
import importlib
import importlib.metadata
import io
import json
import os
from pathlib import Path
import subprocess
import sys
from types import SimpleNamespace

import pytest

from kernel_runtime import native_worker
import worker_bundle


def _digest(data):
    return hashlib.sha256(data).hexdigest()


@pytest.fixture
def bundle(tmp_path):
    base = tmp_path.resolve()
    worker_root = base / "worker"
    worker_root.mkdir()
    (base / "package.json").write_bytes(b'{"version":"1.5.1"}')
    (worker_root / "worker_sources.txt").write_bytes(b"z.py\na.py\n")
    (worker_root / "z.py").write_bytes(b"z\r\n")
    (worker_root / "a.py").write_bytes(b"a\n")
    pins = {name: str(index) for index, name in enumerate(worker_bundle._PACKAGES)}
    (worker_root / "requirements-worker-build.lock").write_text(
        "".join(f"{key}=={value}\n" for key, value in pins.items()), encoding="utf-8"
    )
    root = base / "bin" / "_internal"
    (root / "a").mkdir(parents=True)
    (root / "a" / "α").write_bytes(b"same")
    os.link(root / "a" / "α", root / "a.bin")
    worker = root.parent / ("variant1-worker.exe" if sys.platform == "win32" else "variant1-worker")
    worker.write_bytes(b"worker")
    return SimpleNamespace(
        base=base, worker_root=worker_root, executable=worker, root=root, pins=pins,
        manifest=root.parent / "variant1-worker.json",
    )


def test_source_digest_follows_list_order_and_normalizes_crlf_only(bundle):
    worker_root = bundle.worker_root
    expected = b"z.py\0" + _digest(b"z\n").encode() + b"\na.py\0" + _digest(b"a\n").encode() + b"\n"
    original = worker_bundle.source_identity(worker_root)
    assert original == {"version": "1.5.1", "contract_sha256": _digest(expected)}
    (worker_root / "z.py").write_bytes(b"z\n")
    assert worker_bundle.source_identity(worker_root) == original
    (worker_root / "z.py").write_bytes(b"z\r")
    assert worker_bundle.source_identity(worker_root) != original
    for invalid in ("z.py\nz.py\n", "../package.json\n", "a/../a.py", r"C:\a.py", ""):
        (worker_root / "worker_sources.txt").write_text(invalid, encoding="utf-8")
        with pytest.raises(RuntimeError):
            worker_bundle.source_identity(worker_root)


def test_tree_digest_uses_global_utf8_order_and_counts_each_hardlink(bundle):
    wanted = _digest(b"same")
    expected = f"d\0a\0\0f\0a.bin\0{wanted}\0f\0a/α\0{wanted}\0".encode()
    assert worker_bundle._contents(bundle.executable) == {
        "executable_sha256": _digest(b"worker"), "runtime_sha256": _digest(expected),
        "entries": 3, "bytes": 8,
    }


@pytest.mark.skipif(os.name == "nt", reason="Creating Windows symlinks can require elevation")
def test_links_preserve_literal_target_and_refuse_escaping_dangling_and_cycles(bundle):
    link = bundle.root / "a" / "link"
    link.symlink_to("../a.bin")
    contents = worker_bundle._contents(bundle.executable)
    assert contents["entries"] == 4 and contents["bytes"] == 8
    link.unlink()
    link.symlink_to("./../a.bin")
    assert contents["runtime_sha256"] != worker_bundle._contents(bundle.executable)["runtime_sha256"]
    for target in ("../../_internal/a.bin", "../../variant1-worker", bundle.root / "a.bin", "missing", "link"):
        link.unlink()
        link.symlink_to(target)
        with pytest.raises((RuntimeError, OSError)):
            worker_bundle._contents(bundle.executable)


def _fake_process(monkeypatch, bundle, mode):
    calls = []
    expected = {**worker_bundle._READINESS, "packages": bundle.pins}

    class Process:
        def __init__(self, args, *, cwd, env, stdin, stdout, stderr):
            assert args == [str(bundle.executable), "--worker-readiness"]
            assert stdin == stderr == subprocess.DEVNULL and stdout == subprocess.PIPE
            assert not bundle.manifest.exists()
            assert not set(env).intersection({"SECRET", "HTTP_PROXY", "PYTHONPATH", "AWS_PROFILE"})
            assert env["MPL_IGNORE_SYSTEM_FONTS"] == "1" and env["PIP_NO_INDEX"] == "1"
            assert env["HOME"] == env["TMPDIR"] == str(cwd)
            self.gate = Path(env["VARIANT1_KERNEL_GATE_FILE"])
            self.token = env["VARIANT1_KERNEL_GATE_TOKEN"]
            assert self.gate.parent == cwd and not self.gate.exists()
            self.killed = False
            calls.append(self)
            if mode == "versions":
                expected["packages"]["pip"] = "0"
            report = worker_bundle._line(expected)
            if mode == "duplicate":
                report = b'{"roles":[],' + report[1:]
            elif mode == "oversize":
                report = b"SECRET" * 1000
            elif mode == "failed":
                report = b"failed dependencies\n"
            self.stdout = io.BytesIO(report)

        def __enter__(self):
            return self

        def __exit__(self, *exc):
            return False

        def wait(self, timeout):
            assert timeout == 120
            assert self.gate.read_text(encoding="utf-8") == self.token and len(self.token) == 64
            if mode == "timeout":
                raise subprocess.TimeoutExpired(["SECRET"], timeout)
            if mode == "runtime":
                (bundle.root / "injected").touch()
            if mode == "source":
                (bundle.worker_root / "a.py").write_bytes(b"changed")
            return int(mode in {"exit", "failed"})

        def kill(self):
            self.killed = True

    for name in ("SECRET", "HTTP_PROXY", "PYTHONPATH", "AWS_PROFILE"):
        monkeypatch.setenv(name, "SECRET")
    monkeypatch.setattr(subprocess, "Popen", Process)
    return calls


@pytest.mark.parametrize("mode", [
    "ok", "versions", "duplicate", "oversize", "failed", "timeout", "runtime", "source", "exit",
])
def test_publication_requires_one_isolated_gated_probe_and_unchanged_contents(bundle, monkeypatch, mode):
    calls = _fake_process(monkeypatch, bundle, mode)
    monkeypatch.setattr(worker_bundle.platform, "machine", lambda: "arm64")
    bundle.manifest.write_text("old", encoding="utf-8")
    source = worker_bundle.source_identity(bundle.worker_root)
    if mode == "ok":
        worker_bundle.publish(bundle.root.parent, bundle.worker_root, source)
        assert json.loads(bundle.manifest.read_bytes()) == {
            "schema": "variant1.worker-bundle.v1", "python": "3.13.15", "platform": sys.platform,
            "arch": "aarch64", "protocol": "variant1.repl-protocol.v1",
            "roles": ["repl", "mutation", "extension", "install", "speech"],
            "profiles": ["core.v1", "data.v1"], **source, **worker_bundle._contents(bundle.executable),
        }
    else:
        with pytest.raises(RuntimeError) as error:
            worker_bundle.publish(bundle.root.parent, bundle.worker_root, source)
        assert not bundle.manifest.exists()
        assert "SECRET" not in str(error.value) and str(bundle.base) not in str(error.value)
        if mode == "failed":
            assert "dependencies" in str(error.value)
    assert len(calls) == 1 and calls[0].killed == (mode == "timeout")
    assert calls[0].stdout.tell() <= worker_bundle._PROBE_OUTPUT_BYTES + 1
    assert not calls[0].gate.parent.exists()


def test_probe_is_strictly_gated_and_otherwise_unreachable(monkeypatch, tmp_path, capsys):
    gate = tmp_path / "gate"
    calls = []
    keys = ("VARIANT1_KERNEL_GATE_FILE", "VARIANT1_KERNEL_GATE_TOKEN", "VARIANT1_KERNEL_GATE_TIMEOUT_S")
    for key in keys:
        monkeypatch.delenv(key, raising=False)
    monkeypatch.setattr(native_worker.worker_main, "_force_utf8_standard_streams", lambda: None)
    monkeypatch.setattr(native_worker, "_readiness", lambda: calls.append(set(os.environ)) or 0)
    monkeypatch.setattr(sys, "argv", ["worker", "--python-version"])
    assert native_worker.main() == 0
    assert capsys.readouterr().out.strip() == ".".join(map(str, sys.version_info[:3]))
    monkeypatch.setattr(sys, "argv", ["worker", "--worker-readiness"])
    with pytest.raises(RuntimeError, match="gate is missing"):
        native_worker.main()
    assert not calls
    gate.write_bytes(b"token")
    for key, value in zip(keys, (str(gate), "token", "1")):
        monkeypatch.setenv(key, value)
    assert native_worker.main() == 0
    assert len(calls) == 1 and not calls[0].intersection(keys)


@pytest.mark.parametrize("case,phase", [
    ("ok", None), ("unfrozen", "identity"), ("python", "identity"), ("prefix", "identity"),
    ("profile", "profiles"), ("external", "dependencies"), ("metadata", "dependencies"),
    ("data", "data"), ("missing", "roles"), ("edge", "roles"),
    ("wheel_loader", "roles"), ("wheel_entry", "roles"),
])
def test_frozen_readiness_probes_actual_imports_without_invoking_roles(bundle, monkeypatch, capsys, case, phase):
    root = bundle.root
    imports = []
    profiles = []

    def never(*args, **kwargs):
        pytest.fail("Readiness executed a worker action")

    def state(name):
        profiles.append(name)
        return {"compatible": case != "profile", "installed": {"psutil": bundle.pins["psutil"]}}

    def load(name):
        imports.append(name)
        if case == "data" and name == "plotly.express":
            raise ImportError("SECRET")
        module = SimpleNamespace(__file__=root / (name + ".pyc"), main=never)
        if name == "kernel_runtime.runtime_profile":
            module.CORE_RUNTIME_PROFILE = "core.v1"
            module.DATA_RUNTIME_PROFILE = "data.v1"
            module.runtime_profile = str
            module.installed_profile_state = state
        elif name == "kernel_runtime.repl_protocol":
            module.REPL_PROTOCOL_SCHEMA = "variant1.repl-protocol.v1"
        elif name == "worker_entry" and case == "missing":
            module.main = None
        elif name == "pip._internal.commands.install":
            module.InstallCommand = type("Command", (), {"run": never})
        elif name == "pip._internal.operations.install.wheel":
            if case == "wheel_loader":
                raise RuntimeError("Unable to locate finder for 'pip._vendor.distlib'")
            module.install_wheel = None if case == "wheel_entry" else never
        elif name == "edge_tts":
            module.Communicate = type("Edge", (), {"stream": None if case == "edge" else never})
        if name == "psutil" and case == "external":
            module.__file__ = root.parent / "SECRET"
        module.__version__ = bundle.pins.get(name.replace("_", "-"))
        return module

    def dist(name):
        return SimpleNamespace(version="" if case == "metadata" else bundle.pins[name], locate_file=lambda _: root)

    hooks = []
    with monkeypatch.context() as patch:
        patch.setattr(sys, "frozen", case != "unfrozen", raising=False)
        patch.setattr(sys, "version_info", (3, 13, 14 if case == "python" else 15))
        patch.setattr(sys, "_MEIPASS", str(root), raising=False)
        patch.setattr(sys, "prefix", str(root.parent if case == "prefix" else root))
        patch.setattr(sys, "executable", str(bundle.executable))
        patch.setattr(sys, "argv", [str(bundle.executable)])
        patch.setattr(sys, "addaudithook", hooks.append)
        patch.setattr(importlib, "import_module", load)
        patch.setattr(importlib.metadata, "distribution", dist)
        status = native_worker._readiness()
    captured = capsys.readouterr()
    assert not captured.err
    if phase is None:
        assert status == 0
        assert profiles == ["core.v1", "data.v1"]
        assert {"worker_entry", "pip._internal.cli.main", "kernel_runtime.repl_worker", "edge_tts",
                "pip._internal.operations.install.wheel",
                "kernel_runtime.speech_worker", "kernel_runtime.mutation_worker"}.issubset(imports)
        assert json.loads(captured.out)["packages"]["pip"] == bundle.pins["pip"]
        assert hooks == [native_worker._offline]
        for event in ("socket.connect", "socket.sendto", "socket.getaddrinfo", "subprocess.Popen", "os.system"):
            with pytest.raises(PermissionError):
                hooks[0](event, ())
    else:
        assert status == 1 and captured.out == f"failed {phase}\n"

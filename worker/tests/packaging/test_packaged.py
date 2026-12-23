"""Isolated installed-layout tests. No user profile or system installation."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory

import psutil
import pytest

from tests.host import test_host as development
from tests.host.test_host import BINARY, ROOT, finish, inventory, native_session, provider, running, submit, worker_reply


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
WORKER = os.environ.get("VARIANT1_RUST_TEST_WORKER")
SUFFIX = ".exe" if os.name == "nt" else ""


def _copy_new(source, target):
    if os.path.lexists(target):
        raise FileExistsError(target)
    if sys.platform == "darwin":
        subprocess.run(["/bin/cp", "-cRpH", Path(source).absolute(), target], check=True)
    elif Path(source).is_dir():
        shutil.copytree(source, target, symlinks=True)
    else:
        shutil.copy2(source, target)


def test_package_copy_preserves_links_and_isolates_changes(tmp_path):
    original = tmp_path / "runtime"
    original.mkdir()
    binary = original / "worker"
    binary.write_bytes(b"original")
    binary.chmod(0o700)
    if os.name == "posix":
        (original / "alias").symlink_to(binary.name)

    copied = tmp_path / "Package Δ"
    _copy_new(original, copied)
    entry = copied / binary.name
    assert not entry.samefile(binary)
    assert entry.read_bytes() == b"original"
    if os.name == "posix":
        assert os.access(entry, os.X_OK)
        assert (copied / "alias").readlink() == Path(binary.name)
    entry.write_bytes(b"changed")
    assert binary.read_bytes() == b"original"
    with pytest.raises(FileExistsError):
        _copy_new(binary, entry)
    assert entry.read_bytes() == b"changed"


@pytest.fixture
def bundle(tmp_path_factory, monkeypatch):
    with TemporaryDirectory(prefix="relocated-", dir=tmp_path_factory.getbasetemp()) as stage:
        yield _prepare_bundle(Path(stage), monkeypatch)


def _prepare_bundle(stage, monkeypatch):
    root = stage / "Test 東京" / "Contents" / "Resources"
    host = root / "bin" / ("variant1-host" + SUFFIX)
    host.parent.mkdir(parents=True)
    (root / "config").mkdir()
    version = json.loads((ROOT / "package.json").read_bytes())["version"]
    (root / "package.json").write_text(json.dumps({"version": version}))
    _copy_new(BINARY, host)
    monkeypatch.setattr(development, "ROOT", root)
    monkeypatch.setattr(development, "BINARY", str(host))
    source = development.environment

    def installed(profile, owner):
        env = source(profile, owner)
        env["VARIANT1_RUST_PACKAGED"] = "1"
        return env

    monkeypatch.setattr(development, "environment", installed)
    return root, host, root / "bin" / ("variant1-worker" + SUFFIX)


def copy_package(worker):
    if not WORKER:
        pytest.skip("requires a frozen CPython worker with its bundle manifest")
    source = Path(WORKER)
    assert source.is_absolute()
    _copy_new(source, worker)
    shutil.copy2(source.with_name("variant1-worker.json"), worker.parent)
    _copy_new(source.parent / "_internal", worker.parent / "_internal")


@pytest.fixture
def refused(tmp_path, bundle):
    app, host, worker = bundle
    config = tmp_path / "config"
    config.mkdir()
    settings = config / "llm_config.json"
    settings.write_text("{}")
    env = development.environment(tmp_path, os.getpid())
    env["VARIANT1_RUST_HOST_MODE"] = "native"
    record = tmp_path / "backend.json"

    def refused(reason, *, exe=host, port=record, **changes):
        # A late rejection hashes the entire relocated runtime on a cold disk.
        result = subprocess.run(
            [str(exe), "--app-root", str(app), "--port-file", str(port)],
            cwd=tmp_path, env={**env, **changes}, capture_output=True, timeout=45,
        )
        assert result.returncode and reason in result.stderr, result
        assert not port.exists() and not (tmp_path / "data").exists()

    return refused


def test_unsafe_install_fails_before_dispatch(tmp_path, bundle, refused):
    app, host, worker = bundle
    refused(b"requires explicit native", VARIANT1_RUST_HOST_MODE="adapter")
    refused(b"invalid packaged host selector", VARIANT1_RUST_PACKAGED="maybe")
    refused(b"requires a desktop owner", VARIANT1_UI_PID="")
    refused(b"must be separate", VARIANT1_DATA_DIR=str(app))
    refused(b"must belong to the profile", port=tmp_path / "other.json")
    refused(b"missing installed component")
    (app / "bin/_internal").mkdir()
    refused(b"missing installed component")
    if os.name != "nt":
        worker.symlink_to(host)
        refused(b"invalid installed component")
        worker.unlink()
    worker.write_bytes(b"never launched")
    worker.chmod(0o700)
    refused(b"unexpected installed host", exe=BINARY)
    refused(b"invalid installed worker manifest")
    for content in (b"{}", b"[]" + b" " * 16384, b'{"schema":"unknown"}'):
        worker.with_name("variant1-worker.json").write_bytes(content)
        refused(b"invalid installed worker manifest")
    (app / "package.json").write_text('{"version":"0.not-current"}')
    refused(b"versions differ")


@pytest.mark.skipif(not WORKER, reason="requires the frozen CPython worker and _internal")
def test_installed_host_restores_real_worker_without_checkout(tmp_path, provider, bundle):
    app, _, worker = bundle
    copy_package(worker)
    assert not (app / "worker").exists()
    assert not (app / "backend").exists()
    state = []
    for attempt in range(2):
        with running(tmp_path, mode="native") as host:
            with host.ws() as ws:
                sid = native_session(ws)
                provider.tool = {"code": "import sys; assert sys.frozen; print('範囲')"}
                submit(ws, sid, "packaged-" + str(attempt), "run once")
                finish(ws, sid, "packaged-" + str(attempt))
                result = worker_reply(provider)
                assert result["status"] == "ok" and result["text"].strip() == "範囲", result
                current, = inventory(ws)
                child = psutil.Process(current["pid"])
                assert Path(child.exe()).samefile(worker)
                assert child.ppid() == host.proc.pid
                state.append((sid, current["generation"]))
            host.shutdown()
            assert not child.is_running() and not host.record.exists()
    assert state[0][0] == state[1][0]
    assert state[1][1] > state[0][1] > 0


@pytest.mark.skipif(os.name != "posix" or not WORKER, reason="requires a frozen worker on Unix")
def test_moved_worker_path_with_colon_never_splits_into_search_directories(tmp_path, provider, monkeypatch):
    with TemporaryDirectory(prefix="moved: ", dir=tmp_path.parent) as stage:
        _, _, worker = _prepare_bundle(Path(stage), monkeypatch)
        copy_package(worker)
        monkeypatch.setenv("PATH", ":/usr/bin::/bin:")
        with running(tmp_path, mode="native") as host:
            with host.ws() as ws:
                sid = native_session(ws)
                provider.tool = {"code": (
                    "import os, sys\nassert sys.frozen\n"
                    "print(6 * 7, os.environ['PATH'])"
                )}
                submit(ws, sid, "relocated", "Run one cell")
                finish(ws, sid, "relocated")
                result = worker_reply(provider)
                assert result["status"] == "ok" and result["text"].strip() == "42 /usr/bin:/bin", result
                current, = inventory(ws)
                child = psutil.Process(current["pid"])
                assert Path(child.exe()).samefile(worker)
                assert child.ppid() == host.proc.pid
            host.shutdown()
            assert not child.is_running() and not host.record.exists()


def test_worker_contract_and_payload_are_checked_before_publication(tmp_path, bundle, refused):
    _, _, worker = bundle
    copy_package(worker)
    manifest = worker.with_name("variant1-worker.json")
    original = manifest.read_bytes()
    identity = json.loads(original)
    for key, bad in {
        "schema": "variant1.worker-bundle.v2",
        "contract_sha256": "0" * 64,
        "protocol": "variant1.repl-protocol.v0",
        "platform": "unlisted",
        "arch": "wrong",
        "python": "3.13.0",
        "version": "0.stale",
        "roles": ["repl"],
        "profiles": ["core.v1"],
        "extra": False,
    }.items():
        manifest.write_text(json.dumps({**identity, key: bad}))
        refused(b"invalid installed worker manifest")
    manifest.write_bytes(b'{"schema":"ignored",' + original[1:])
    refused(b"invalid installed worker manifest")
    manifest.write_bytes(original)
    with worker.open("r+b") as binary:
        first = binary.read(1)
        binary.seek(0)
        binary.write(bytes([first[0] ^ 1]))
    refused(b"installed worker executable mismatch")
    with worker.open("r+b") as binary:
        binary.write(first)

    runtime = worker.with_name("_internal")
    extra = runtime / "untracked"
    extra.write_bytes(b"")
    refused(b"invalid installed worker runtime")
    extra.unlink()
    entry = next(p for p in runtime.iterdir() if not p.is_symlink() and p.is_file() and p.stat().st_size)
    backup = worker.with_name("withdrawn")
    entry.rename(backup)
    refused(b"installed worker runtime mismatch")
    if os.name != "nt":
        entry.symlink_to(Path("..") / backup.name)
        refused(b"invalid installed worker runtime")
        entry.unlink()
    altered = bytearray(backup.read_bytes())
    altered[-1] ^= 1
    entry.write_bytes(altered)
    refused(b"installed worker runtime mismatch")
    entry.unlink()
    backup.rename(entry)
    settings = tmp_path / "config" / "llm_config.json"
    settings.write_text(json.dumps({"action_surface": {"kernel": {"worker_executable": BINARY}}}))
    refused(b"requires the installed worker")

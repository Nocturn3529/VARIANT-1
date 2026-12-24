"""Exercise offline Rust staging in disposable directories without launching an application."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory

import pytest

from tests.host.test_host import BINARY, ROOT
from tests.packaging.test_installation import RESOURCES, inspect
from tests.packaging.test_packaged import SUFFIX, WORKER

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


@pytest.fixture(name="tmp_path")
def staging_directory(tmp_path_factory):
    with TemporaryDirectory(prefix="staging-", dir=tmp_path_factory.getbasetemp()) as stage:
        yield Path(stage)


def stage(home, desktop, worker, destination, code=0, *extra):
    env = {key: os.environ[key] for key in ("SYSTEMROOT", "WINDIR") if key in os.environ}
    profile = home / "untouched"
    env.update(HOME=str(home), USERPROFILE=str(home), PATH=str(home / "no helpers"),
               VARIANT1_RUST_PACKAGED="1", VARIANT1_DATA_DIR=str(profile),
               VARIANT1_NATIVE_DATA_DIR=str(profile), VARIANT1_RUST_HOST_MODE="adapter")
    run = subprocess.run(
        [BINARY, "--stage-installation", "--desktop", desktop, "--worker", worker,
         "--out", destination, *extra], cwd=home, env=env, timeout=90,
        capture_output=True, text=True,
    )
    assert run.returncode == code, (run.stdout, run.stderr)
    assert not run.stderr and str(home) not in run.stdout and not profile.exists()
    assert not list(home.glob(".variant1-stage-*")) and not (home / "backend.json").exists()
    if code == 2:
        assert not run.stdout
        return None
    result = json.loads(run.stdout)
    assert result["schema"] == "variant1.installation-stage.v1"
    if code:
        assert result["status"] == "blocked" and set(result) == {"schema", "status", "reason"}
    return result


def test_stage_rejects_occupied_unsafe_or_incomplete_destinations(tmp_path):
    app = tmp_path / "Existing.app"
    app.mkdir()
    marker = app / "owned"
    marker.write_bytes(b"original")
    for out in (app, tmp_path / "missing" / "App.app"):
        assert stage(tmp_path, BINARY, BINARY, out, 1)["reason"] == "destination_unavailable"
    assert list(app.iterdir()) == [marker] and marker.read_bytes() == b"original"
    stage(tmp_path, BINARY, BINARY, "relative.app", 2)
    stage(tmp_path, BINARY, BINARY, app / ".." / "New.app", 2)
    stage(tmp_path, BINARY, BINARY, app, 2, "--replace")
    stage(tmp_path, BINARY, BINARY, app, 2, "--managed-browser-from", ".")
    if sys.platform == "darwin":
        stage(tmp_path, BINARY, BINARY, tmp_path / "no-extension", 2)
    if os.name != "nt":
        link = tmp_path / "Dangling.app"
        link.symlink_to(tmp_path / "missing")
        assert stage(tmp_path, BINARY, BINARY, link, 1)["reason"] == "destination_unavailable"
        assert link.is_symlink() and not link.exists()


def test_stage_refuses_invalid_worker_and_nested_output(tmp_path):
    worker = tmp_path / ("variant1-worker" + SUFFIX)
    worker.write_bytes(b"worker")
    worker.chmod(0o700)
    runtime = tmp_path / "_internal"
    runtime.mkdir()
    app = tmp_path / "New.app"
    assert stage(tmp_path, BINARY, worker, app, 1)["reason"] == "worker_unverified"
    manifest = tmp_path / "variant1-worker.json"
    manifest.write_bytes(b"{}")
    assert stage(tmp_path, BINARY, worker, app, 1)["reason"] == "worker_unverified"
    if WORKER:
        shutil.copyfile(Path(WORKER).with_name(manifest.name), manifest)
        assert stage(tmp_path, BINARY, worker, app, 1)["reason"] == "worker_unverified"
        shutil.copy2(WORKER, worker)
        assert stage(tmp_path, BINARY, worker, app, 1)["reason"] == "worker_unverified"
        assert stage(tmp_path, BINARY, worker, runtime / app.name, 1)["reason"] == "worker_unverified"
    assert not app.exists() and not list(runtime.iterdir())


def digest(file):
    with Path(file).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def verify(home, app, record, code=0, *, inspector=BINARY):
    env = {key: os.environ[key] for key in ("SYSTEMROOT", "WINDIR") if key in os.environ}
    env.update(HOME=str(home), USERPROFILE=str(home), PATH=str(home / "no helpers"),
               VARIANT1_DATA_DIR=str(home / "no-profile"), VARIANT1_RUST_HOST_MODE="adapter")
    run = subprocess.run([inspector, "--verify-installation", app, "--record", record],
                         cwd=home, env=env, capture_output=True, text=True, timeout=90)
    assert run.returncode == code and not run.stderr, (run.stdout, run.stderr)
    assert not (home / "no-profile").exists() and not (home / "backend.json").exists()
    assert not (home / "app-executed").exists()
    assert str(home) not in run.stdout and "private-sentinel" not in run.stdout
    if code == 2:
        assert not run.stdout
        return None
    result = json.loads(run.stdout)
    assert result["schema"] == "variant1.installation-verification.v1"
    if code:
        assert result["status"] == "blocked" and set(result) == {"schema", "status", "reason"}
    return result


def test_trusted_inspector_requires_a_separate_bounded_record(tmp_path):
    app = tmp_path / "Independent.app"
    app.mkdir()
    record = tmp_path / "stage.json"
    verify(tmp_path, "relative", record, 2)
    verify(tmp_path, app, "relative", 2)
    for data in [b"private-sentinel", b"{}", b'{"status":"staged","status":"ok"}', b" " * 17000]:
        record.write_bytes(data)
        assert verify(tmp_path, app, record, 1)["reason"] == "record_unavailable"


@pytest.mark.skipif(not WORKER, reason="requires the frozen worker distribution")
def test_stage_verifies_copied_components_and_moves_without_a_checkout(tmp_path):
    desktop = tmp_path / ("test desktop" + SUFFIX)
    desktop.write_bytes(b"never run this desktop")
    desktop.chmod(0o700)
    app = tmp_path / "New 東京.app"
    result = stage(tmp_path, desktop, WORKER, app)
    assert result["status"] == "staged" and result["desktop_verified"] is True
    assert result["desktop_sha256"] == digest(desktop)
    assert result["host_sha256"] == digest(BINARY) and result["worker_sha256"] == digest(WORKER)
    assert stage(tmp_path, desktop, WORKER, app, 1)["reason"] == "destination_unavailable"
    moved = app.rename(tmp_path / "Moved Ω.app")
    if sys.platform == "darwin":
        import plistlib
        info = plistlib.loads((moved / "Contents/Info.plist").read_bytes())
        assert info["NSMicrophoneUsageDescription"] and info["CFBundleExecutable"] == "variant1-desktop"
        ui, root = moved / "Contents/MacOS", moved / "Contents/Resources"
    else:
        ui = root = moved
    assert digest(ui / ("variant1-desktop" + SUFFIX)) == digest(desktop)
    for name in RESOURCES:
        assert (root / name).read_bytes() == (ROOT / name).read_bytes()
    host = root / "bin" / ("variant1-host" + SUFFIX)
    record = tmp_path / "stage.json"
    record.write_text(json.dumps(result))
    assert len(result["tree_sha256"]) == 64
    assert verify(tmp_path, moved, record) == {
        **result, "schema": "variant1.installation-verification.v1", "status": "ok"
    }
    report = inspect(host, tmp_path, "--desktop-sha256", digest(desktop))
    assert {**report, "tree_sha256": result["tree_sha256"]} == {
        **result, "schema": "variant1.installation-check.v1", "status": "ok"
    }
    assert "managed_browser_sha256" not in report and not (root / "runtimes").exists()
    assert "desktop_driver_sha256" not in report and not (root / "bin/cua-driver").exists()

    if os.name == "posix":
        installed = ui / "variant1-desktop"
        before = installed.stat().st_mode & 0o7777
        if sys.platform == "darwin" and installed.stat().st_gid != os.getegid():
            os.chown(installed, -1, os.getegid())
        for mode in (0o600, 0o601, 0o610, 0o4700, 0o2700):
            installed.chmod(mode)
            assert installed.stat().st_mode & 0o7777 == mode
            if mode in (0o601, 0o610) and os.access(installed, os.X_OK):
                continue
            assert verify(tmp_path, moved, record, 1)["reason"] == "desktop_unverified"
            assert inspect(host, tmp_path, code=1)["reason"] == "desktop_unverified"
        installed.chmod(before)
        desktop.chmod(0o4700)
        rejected = tmp_path / "Rejected.app"
        assert stage(tmp_path, desktop, WORKER, rejected, 1)["reason"] == "executable_unavailable"
        assert not rejected.exists()
        desktop.chmod(0o700)

    inside = moved / "inside.json"
    inside.write_bytes(record.read_bytes())
    assert verify(tmp_path, moved, inside, 1)["reason"] == "record_unavailable"
    inside.unlink()
    if os.name != "nt":
        indirect = tmp_path / "link"
        indirect.symlink_to(record)
        assert verify(tmp_path, moved, indirect, 1)["reason"] == "record_unavailable"
    record.write_text(json.dumps({**result, "worker_sha256": "0" * 64}))
    assert verify(tmp_path, moved, record, 1)["reason"] == "inventory_unverified"
    record.write_text(json.dumps(result))
    extra = root / "bin/extra"
    extra.write_bytes(b"private-sentinel")
    assert verify(tmp_path, moved, record, 1)["reason"] == "inventory_unverified"
    extra.unlink()
    metadata = moved / "Contents/Info.plist" if sys.platform == "darwin" else root / "package.json"
    data = metadata.read_bytes()
    metadata.write_bytes(data + b" ")
    assert verify(tmp_path, moved, record, 1)["reason"] == "inventory_unverified"
    metadata.write_bytes(data)
    host.unlink()
    host.write_bytes(b"#!/bin/sh\n: > \"$HOME/app-executed\"\n")
    host.chmod(0o700)
    assert verify(tmp_path, moved, record, 1)["reason"] == "installation_unavailable"


@pytest.mark.skipif(not WORKER, reason="requires the frozen worker distribution")
def test_stage_rejects_unverified_driver_without_launching_it(tmp_path):
    desktop = tmp_path / ("dummy desktop" + SUFFIX)
    desktop.write_bytes(b"never run this desktop")
    desktop.chmod(0o700)
    app = tmp_path / "Driver.app"
    opt = "--desktop-driver-from"
    source = tmp_path / "test driver"
    source.mkdir()
    for options in ((opt,), (opt, "relative"), (opt, source, opt, source)):
        assert stage(tmp_path, desktop, WORKER, app, 2, *options) is None
    version = source / "VERSION"
    binary = source / ("CuaDriver.app/Contents/MacOS/cua-driver"
                       if sys.platform == "darwin" else "cua-driver" + SUFFIX)
    binary.parent.mkdir(parents=True, exist_ok=True)
    binary.write_bytes(b"#!/bin/sh\n: > \"$HOME/driver-started\"\n")
    binary.chmod(0o700)
    pin = (ROOT / "scripts/driver/cua-driver.version").read_bytes().strip()
    for contents in (None, b"0.0.0", pin + b" " * 70):
        if contents is not None:
            version.write_bytes(contents)
        result = stage(tmp_path, desktop, WORKER, app, 1, opt, source)
        assert result["reason"] == "desktop_driver_unverified" and not app.exists()
    version.write_bytes(pin + b"\n")
    if sys.platform == "darwin":
        result = stage(tmp_path, desktop, WORKER, app, 1, opt, source)
        assert result["reason"] == "desktop_driver_unverified" and not app.exists()
    else:
        result = stage(tmp_path, desktop, WORKER, app, 0, opt, source)
        assert result["desktop_driver_sha256"] == digest(binary)
        (app / "bin/cua-driver" / binary.name).write_bytes(b"changed")
        host = app / "bin" / ("variant1-host" + SUFFIX)
        assert inspect(host, tmp_path, code=1)["reason"] == "desktop_driver_unverified"
    assert not (tmp_path / "driver-started").exists()


@pytest.mark.skipif(not WORKER or sys.platform != "darwin" or
                    os.environ.get("VARIANT1_RUST_TEST_DRIVER_PACKAGE") != "1",
                    reason="requires the local signed macOS driver and frozen worker")
def test_stage_verifies_the_signed_driver_again_after_relocation(tmp_path):
    desktop = tmp_path / "dummy desktop"
    desktop.write_bytes(b"never run this desktop")
    desktop.chmod(0o700)
    app = tmp_path / "With driver.app"
    result = stage(tmp_path, desktop, WORKER, app, 0, "--desktop-driver-from", ROOT / "bin/cua-driver")
    root = app.rename(tmp_path / "Moved Ω.app") / "Contents/Resources/bin"
    host, driver = root / "variant1-host", root / "cua-driver"
    record = tmp_path / "driver.json"
    record.write_text(json.dumps(result))
    assert verify(tmp_path, root.parents[2], record)["desktop_driver_sha256"] == result["desktop_driver_sha256"]
    assert (root / "cua-driver.sha256").read_text() == result["desktop_driver_sha256"]
    assert inspect(host, tmp_path)["desktop_driver_sha256"] == result["desktop_driver_sha256"]
    (driver / "CuaDriver.app/Contents/MacOS/cua-driver").write_bytes(b"changed")
    assert inspect(host, tmp_path, code=1)["reason"] == "desktop_driver_unverified"


@pytest.mark.skipif(not WORKER or os.environ.get("VARIANT1_RUST_TEST_BROWSER") != "1",
                    reason="requires the frozen worker and pinned browser payload")
def test_managed_browser_is_explicit_and_verified_after_move(tmp_path):
    desktop = tmp_path / ("dummy desktop" + SUFFIX)
    desktop.write_bytes(b"never run this desktop")
    desktop.chmod(0o700)
    app = tmp_path / "Browser.app"
    opt = "--managed-browser-from"
    missing = stage(tmp_path, desktop, WORKER, app, 1, opt, tmp_path)
    assert missing["reason"] == "managed_browser_unverified" and not app.exists()
    result = stage(tmp_path, desktop, WORKER, app, 0, opt, ROOT)
    signature = result["managed_browser_sha256"]
    assert len(signature) == 64
    moved = app.rename(tmp_path / "Managed Ω.app")
    record = tmp_path / "managed.json"
    record.write_text(json.dumps(result))
    assert verify(tmp_path, moved, record)["managed_browser_sha256"] == signature
    root = moved / "Contents/Resources" if sys.platform == "darwin" else moved
    host = root / "bin" / ("variant1-host" + SUFFIX)
    browser = root / "runtimes/playwright"
    assert (browser.parent / "playwright.sha256").read_text() == signature
    assert not (browser / "browsers/.links").exists()
    assert inspect(host, tmp_path)["managed_browser_sha256"] == signature
    (browser / "driver/package/cli.js").write_bytes(b"changed without removing the entry")
    assert inspect(host, tmp_path, code=1)["reason"] == "managed_browser_unverified"

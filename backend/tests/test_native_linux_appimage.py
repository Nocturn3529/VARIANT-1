"""Unit tests for the Linux AppImage packager and XDG installer helpers."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
from types import SimpleNamespace

import pytest


pytestmark = pytest.mark.skipif(sys.platform != "linux", reason="Linux AppImage packaging")

SCRIPTS = Path(__file__).resolve().parents[2] / "scripts"


def _load(name: str, filename: str):
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / filename)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    try:
        spec.loader.exec_module(module)
    except BaseException:
        sys.modules.pop(name, None)
        raise
    return module


def _write_app(path: Path, data: bytes) -> str:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    path.chmod(0o755)
    return hashlib.sha256(data).hexdigest()


def _record(version: str, sha256: str) -> dict:
    return {
        "version": version,
        "appimage_sha256": sha256,
        "tree_sha256": "1" * 64,
        "host_sha256": "2" * 64,
        "worker_sha256": "3" * 64,
        "worker_contract_sha256": "4" * 64,
        "managed_browser_sha256": None,
    }


def _stage(version: str) -> dict:
    return {
        "schema": "variant1.installation-stage.v1",
        "status": "staged",
        "platform": "linux",
        "arch": "x86_64",
        "version": version,
        "tree_sha256": "1" * 64,
        "host_sha256": "2" * 64,
        "worker_sha256": "3" * 64,
        "worker_contract_sha256": "4" * 64,
        "managed_browser_sha256": None,
        "desktop_sha256": "5" * 64,
    }


def _save_state(inst, prefix: Path, state: dict) -> None:
    inst.atomic_write_json(prefix / inst.STATE_NAME, state)


def _installed_state(current: dict, previous: dict | None = None, pending: dict | None = None) -> dict:
    return {
        "schema": "variant1.linux-install-state.v1",
        "status": "installed",
        "current": current,
        "previous": previous,
        "integration": {"desktop_file": "previous.desktop", "launcher": "previous-link", "icons": []},
        "pending_tx": pending,
    }


def _args(prefix: Path, tmp_path: Path, **extra) -> SimpleNamespace:
    values = {
        "prefix": prefix,
        "xdg_data_home": tmp_path / "xdg",
        "bin_dir": tmp_path / "bin",
    }
    values.update(extra)
    return SimpleNamespace(**values)


def _package_args(prefix: Path, tmp_path: Path, appimage: Path, sha256: str, **extra) -> SimpleNamespace:
    values = _args(
        prefix,
        tmp_path,
        appimage=appimage,
        sha256=sha256,
        record=tmp_path / "stage.json",
        host=tmp_path / "host",
        cancel_at=None,
        interrupt_at=None,
    )
    values.xdg_data_home = tmp_path / "xdg"
    values.bin_dir = tmp_path / "bin"
    return SimpleNamespace(**{**vars(values), **extra})


@pytest.fixture
def inst_env(monkeypatch, tmp_path):
    inst = _load("inst_linux_native", "install-linux-native.py")
    calls: list[tuple[Path, str]] = []

    def fake_integration(live, version, xdg_data_home, bin_dir):
        calls.append((Path(live), str(version)))
        return {
            "desktop_file": str(Path(xdg_data_home) / "applications/variant1-native.desktop"),
            "launcher": str(Path(bin_dir) / "variant1-native"),
            "icons": [],
        }

    monkeypatch.setattr(inst, "install_desktop_integration", fake_integration)
    return inst, calls


def test_appimage_desktop_entry_apprun_and_filename(tmp_path: Path) -> None:
    pkg = _load("pkg_linux_appimage", "package-linux-appimage.py")
    tree = "a" * 64
    assert pkg.appimage_filename("0.1.1-preview.4", tree) == f"VARIANT-1-native-0.1.1-preview.4-x86_64-{'a' * 16}.AppImage"
    with pytest.raises(AssertionError):
        pkg.appimage_filename("0.1.1/../bad", tree)
    with pytest.raises(AssertionError):
        pkg.appimage_filename("0.1.1", "short")

    desktop = tmp_path / "variant1-native.desktop"
    desktop.write_text(pkg.render_appdir_desktop_entry("0.1.1-preview.4"), encoding="utf-8")
    validator = shutil.which("desktop-file-validate")
    if validator:
        subprocess.run([validator, str(desktop)], check=True)
    text = desktop.read_text(encoding="utf-8")
    assert "StartupWMClass=variant1.native" in text
    assert "Icon=variant1-native" in text
    assert "Exec=AppRun %U" in text

    apprun = pkg.render_apprun()
    assert apprun.startswith("#!/bin/sh\n")
    assert "usr/lib/variant1/variant1-desktop" in apprun


def test_populate_appdir_preserves_relative_symlinks_and_icons(tmp_path: Path) -> None:
    pkg = _load("pkg_linux_appimage", "package-linux-appimage.py")
    staged = tmp_path / "staged"
    (staged / "bin").mkdir(parents=True)
    (staged / "variant1-desktop").write_bytes(b"desktop")
    (staged / "variant1-desktop").chmod(0o700)
    (staged / "bin/lib.so.1").write_bytes(b"lib")
    os.symlink("lib.so.1", staged / "bin/lib.so")

    appdir = tmp_path / "VARIANT-1-Native.AppDir"
    pkg.populate_appdir(appdir, staged, "0.1.1-preview.4", SCRIPTS.parent)
    safety = pkg.validate_tree_safety(appdir)
    assert safety["symlinks"] >= 2
    assert (appdir / "AppRun").is_file()
    assert stat.S_IMODE((appdir / "AppRun").lstat().st_mode) == 0o755
    assert (appdir / ".DirIcon").is_symlink()
    assert (appdir / "variant1-native.png").is_file()
    for size in pkg.ICON_SIZES:
        assert (appdir / f"usr/share/icons/hicolor/{size}x{size}/apps/variant1-native.png").is_file()
    assert os.readlink(appdir / "usr/lib/variant1/bin/lib.so") == "lib.so.1"


def test_installed_desktop_entry_escapes_spaces_and_validates(tmp_path: Path) -> None:
    inst = _load("inst_linux_native", "install-linux-native.py")
    target = tmp_path / "Apps Dir" / "VARIANT-1-Native.AppImage"
    target.parent.mkdir(parents=True)
    target.write_bytes(b"stub")
    target.chmod(0o755)
    desktop = tmp_path / "variant1-native.desktop"
    desktop.write_text(inst.render_installed_desktop_entry(target, "0.1.1-preview.4"), encoding="utf-8")
    validator = shutil.which("desktop-file-validate")
    if validator:
        subprocess.run([validator, str(desktop)], check=True)
    text = desktop.read_text(encoding="utf-8")
    assert f"TryExec={target}" in text
    assert "StartupWMClass=variant1.native" in text


def test_installer_recovers_interrupted_upgrade_after_replace(inst_env, monkeypatch, tmp_path: Path) -> None:
    inst, calls = inst_env
    prefix = tmp_path / "prefix"
    prefix.mkdir()
    v1 = _write_app(prefix / inst.INSTALLED_NAME, b"appimage-v1")
    v1_record = _record("0.1.1-preview.3", v1)
    _save_state(inst, prefix, _installed_state(v1_record))
    source = tmp_path / "downloads" / "v2.AppImage"
    v2 = _write_app(source, b"appimage-v2")
    monkeypatch.setattr(inst, "verify_appimage", lambda *a, **k: _stage("0.1.1-preview.4"))

    upgrade_args = _package_args(prefix, tmp_path, source, v2, interrupt_at="upgrade_after_replace")
    with pytest.raises(inst.InstallError, match="Simulated upgrade interruption"):
        inst.cmd_upgrade(upgrade_args)

    # The crash point leaves the new AppImage live and the old one as backup.
    assert (prefix / inst.INSTALLED_NAME).read_bytes() == b"appimage-v2"
    assert (prefix / inst.BACKUP_NAME).read_bytes() == b"appimage-v1"
    assert not os.path.lexists(prefix / inst.CANDIDATE_NAME)
    crashed = json.loads((prefix / inst.STATE_NAME).read_text(encoding="utf-8"))
    assert crashed["current"]["appimage_sha256"] == v1
    assert crashed["pending_tx"]["kind"] == "upgrade"

    recovered = inst.cmd_recover(_args(prefix, tmp_path))
    assert recovered["status"] == "installed"
    assert recovered["recovered_from"] == "upgrade"
    assert recovered["current"]["appimage_sha256"] == v1
    assert recovered["previous"] is None
    assert recovered["pending_tx"] is None
    assert (prefix / inst.INSTALLED_NAME).read_bytes() == b"appimage-v1"
    assert not os.path.lexists(prefix / inst.BACKUP_NAME)
    assert not os.path.lexists(prefix / inst.CANDIDATE_NAME)
    assert calls[-1][1] == "0.1.1-preview.3"

    # Recovery is clean and the same upgrade can now proceed normally.
    clean = inst.cmd_recover(_args(prefix, tmp_path))
    assert clean["status"] == "clean"
    upgraded = inst.cmd_upgrade(_package_args(prefix, tmp_path, source, v2))
    assert upgraded["current"]["appimage_sha256"] == v2
    assert upgraded["previous"]["appimage_sha256"] == v1
    assert (prefix / inst.INSTALLED_NAME).read_bytes() == b"appimage-v2"
    assert (prefix / inst.BACKUP_NAME).read_bytes() == b"appimage-v1"


def test_installer_recovers_interrupted_upgrade_after_backup(inst_env, monkeypatch, tmp_path: Path) -> None:
    inst, _calls = inst_env
    prefix = tmp_path / "prefix"
    prefix.mkdir()
    v1 = _write_app(prefix / inst.INSTALLED_NAME, b"appimage-v1")
    _save_state(inst, prefix, _installed_state(_record("0.1.1-preview.3", v1)))
    source = tmp_path / "downloads" / "v2.AppImage"
    v2 = _write_app(source, b"appimage-v2")
    monkeypatch.setattr(inst, "verify_appimage", lambda *a, **k: _stage("0.1.1-preview.4"))

    with pytest.raises(inst.InstallError, match="Simulated upgrade interruption"):
        inst.cmd_upgrade(_package_args(prefix, tmp_path, source, v2, interrupt_at="upgrade_after_backup"))
    assert not os.path.lexists(prefix / inst.INSTALLED_NAME)
    assert (prefix / inst.BACKUP_NAME).read_bytes() == b"appimage-v1"
    assert (prefix / inst.CANDIDATE_NAME).read_bytes() == b"appimage-v2"

    recovered = inst.cmd_recover(_args(prefix, tmp_path))
    assert recovered["recovered_from"] == "upgrade"
    assert recovered["current"]["appimage_sha256"] == v1
    assert (prefix / inst.INSTALLED_NAME).read_bytes() == b"appimage-v1"
    assert not os.path.lexists(prefix / inst.CANDIDATE_NAME)


def test_installer_recovers_rollback_after_aside_and_preserves_returned(inst_env, tmp_path: Path) -> None:
    inst, calls = inst_env
    prefix = tmp_path / "prefix"
    prefix.mkdir()
    v1 = _write_app(prefix / inst.INSTALLED_NAME, b"appimage-v1")
    v1_record = _record("0.1.1-preview.3", v1)
    _save_state(inst, prefix, _installed_state(v1_record))

    # Simulate a completed prior upgrade to v2: live=v2, backup=v1, previous=v1.
    v2_bytes = b"appimage-v2"
    v2 = hashlib.sha256(v2_bytes).hexdigest()
    v2_record = _record("0.1.1-preview.4", v2)
    _write_app(prefix / inst.INSTALLED_NAME, v2_bytes)
    _write_app(prefix / inst.BACKUP_NAME, b"appimage-v1")
    _save_state(inst, prefix, _installed_state(v2_record, previous=v1_record))

    with pytest.raises(inst.InstallError, match="Simulated rollback interruption"):
        inst.cmd_rollback(_args(prefix, tmp_path, interrupt_at="rollback_after_aside"))
    assert not os.path.lexists(prefix / inst.INSTALLED_NAME)
    assert (prefix / inst.BACKUP_NAME).read_bytes() == b"appimage-v1"
    assert (prefix / inst.RETURNED_NAME).read_bytes() == v2_bytes

    recovered = inst.cmd_recover(_args(prefix, tmp_path))
    assert recovered["recovered_from"] == "rollback"
    assert recovered["status"] == "installed"
    assert recovered["returned_preserved"] is True
    assert recovered["current"]["appimage_sha256"] == v1
    assert recovered["previous"] is None
    assert recovered["pending_tx"] is None
    assert (prefix / inst.INSTALLED_NAME).read_bytes() == b"appimage-v1"
    assert (prefix / inst.RETURNED_NAME).read_bytes() == v2_bytes
    assert not os.path.lexists(prefix / inst.BACKUP_NAME)
    assert calls[-1][1] == "0.1.1-preview.3"


def test_installer_recover_rollback_is_idempotent_after_backup_replaced_live(inst_env, tmp_path: Path) -> None:
    inst, calls = inst_env
    prefix = tmp_path / "prefix"
    prefix.mkdir()
    v1 = _write_app(prefix / inst.INSTALLED_NAME, b"appimage-v1")
    v2 = hashlib.sha256(b"appimage-v2").hexdigest()
    v1_record = _record("0.1.1-preview.3", v1)
    v2_record = _record("0.1.1-preview.4", v2)
    _write_app(prefix / inst.RETURNED_NAME, b"appimage-v2")
    crash_state = _installed_state(
        v2_record,
        previous=v1_record,
        pending={"kind": "rollback", "previous": v1_record, "candidate": v2_record},
    )
    _save_state(inst, prefix, crash_state)

    recovered = inst.cmd_recover(_args(prefix, tmp_path))
    assert recovered["recovered_from"] == "rollback"
    assert recovered["returned_preserved"] is True
    assert recovered["current"]["appimage_sha256"] == v1
    assert recovered["previous"] is None
    assert recovered["pending_tx"] is None
    assert (prefix / inst.INSTALLED_NAME).read_bytes() == b"appimage-v1"
    assert (prefix / inst.RETURNED_NAME).read_bytes() == b"appimage-v2"
    assert calls[-1][1] == "0.1.1-preview.3"


def test_installer_recover_rollback_before_aside_completes(inst_env, tmp_path: Path) -> None:
    inst, _calls = inst_env
    prefix = tmp_path / "prefix"
    prefix.mkdir()
    v2 = _write_app(prefix / inst.INSTALLED_NAME, b"appimage-v2")
    v1 = _write_app(prefix / inst.BACKUP_NAME, b"appimage-v1")
    v1_record = _record("0.1.1-preview.3", v1)
    v2_record = _record("0.1.1-preview.4", v2)
    _save_state(
        inst,
        prefix,
        _installed_state(
            v2_record,
            previous=v1_record,
            pending={"kind": "rollback", "previous": v1_record, "candidate": v2_record},
        ),
    )

    recovered = inst.cmd_recover(_args(prefix, tmp_path))
    assert recovered["recovered_from"] == "rollback"
    assert recovered["returned_preserved"] is True
    assert recovered["current"]["appimage_sha256"] == v1
    assert recovered["previous"] is None
    assert (prefix / inst.INSTALLED_NAME).read_bytes() == b"appimage-v1"
    assert (prefix / inst.RETURNED_NAME).read_bytes() == b"appimage-v2"


def test_installer_interrupted_install_rolls_forward(inst_env, monkeypatch, tmp_path: Path) -> None:
    inst, calls = inst_env
    prefix = tmp_path / "prefix"
    prefix.mkdir()
    source = tmp_path / "downloads" / "v2.AppImage"
    v2 = _write_app(source, b"appimage-v2")
    monkeypatch.setattr(inst, "verify_appimage", lambda *a, **k: _stage("0.1.1-preview.4"))

    with pytest.raises(inst.InstallError, match="Simulated install interruption"):
        inst.cmd_install(_package_args(prefix, tmp_path, source, v2, interrupt_at="install_after_replace"))
    assert (prefix / inst.INSTALLED_NAME).read_bytes() == b"appimage-v2"
    assert not os.path.lexists(prefix / inst.CANDIDATE_NAME)
    crashed = json.loads((prefix / inst.STATE_NAME).read_text(encoding="utf-8"))
    assert crashed["status"] == "installing"
    assert crashed["current"] is None
    assert crashed["pending_tx"]["kind"] == "install"

    recovered = inst.cmd_recover(_args(prefix, tmp_path))
    assert recovered["recovered_from"] == "install"
    assert recovered["status"] == "installed"
    assert recovered["current"]["appimage_sha256"] == v2
    assert recovered["previous"] is None
    assert recovered["pending_tx"] is None
    assert (prefix / inst.STATE_NAME).is_file()
    assert calls[-1][1] == "0.1.1-preview.4"


def test_installer_recover_pending_install_before_replace_moves_candidate(inst_env, tmp_path: Path) -> None:
    inst, _calls = inst_env
    prefix = tmp_path / "prefix"
    prefix.mkdir()
    candidate = prefix / inst.CANDIDATE_NAME
    v2 = _write_app(candidate, b"appimage-v2")
    record = _record("0.1.1-preview.4", v2)
    _save_state(
        inst,
        prefix,
        {
            "schema": "variant1.linux-install-state.v1",
            "status": "installing",
            "current": None,
            "previous": None,
            "integration": None,
            "pending_tx": {"kind": "install", "previous": None, "candidate": record},
        },
    )
    recovered = inst.cmd_recover(_args(prefix, tmp_path))
    assert recovered["recovered_from"] == "install"
    assert recovered["current"]["appimage_sha256"] == v2
    assert (prefix / inst.INSTALLED_NAME).read_bytes() == b"appimage-v2"
    assert not os.path.lexists(prefix / inst.CANDIDATE_NAME)


def test_installer_cancel_hooks_and_uninstall_preserve_unrelated_files(inst_env, monkeypatch, tmp_path: Path) -> None:
    inst, _calls = inst_env
    prefix = tmp_path / "prefix"
    prefix.mkdir()
    marker = prefix / "user-profile-marker.txt"
    marker.write_text("keep-me\n", encoding="utf-8")
    source = tmp_path / "downloads" / "v1.AppImage"
    v1 = _write_app(source, b"appimage-v1")
    monkeypatch.setattr(inst, "verify_appimage", lambda *a, **k: _stage("0.1.1-preview.3"))

    for phase in ("before_prepare", "after_prepare", "before_replace"):
        with pytest.raises(inst.CancelledError):
            inst.cmd_install(_package_args(prefix, tmp_path, source, v1, cancel_at=phase))
        assert not os.path.lexists(prefix / inst.INSTALLED_NAME)
        assert not os.path.lexists(prefix / inst.CANDIDATE_NAME)
        assert not os.path.lexists(prefix / inst.STATE_NAME)

    installed = inst.cmd_install(_package_args(prefix, tmp_path, source, v1))
    assert installed["status"] == "installed"
    assert installed["current"]["appimage_sha256"] == v1

    source2 = tmp_path / "downloads" / "v2.AppImage"
    v2 = _write_app(source2, b"appimage-v2")
    monkeypatch.setattr(inst, "verify_appimage", lambda *a, **k: _stage("0.1.1-preview.4"))
    for phase in ("before_prepare", "after_prepare", "before_replace"):
        with pytest.raises(inst.CancelledError):
            inst.cmd_upgrade(_package_args(prefix, tmp_path, source2, v2, cancel_at=phase))
        assert (prefix / inst.INSTALLED_NAME).read_bytes() == b"appimage-v1"
        assert json.loads((prefix / inst.STATE_NAME).read_text(encoding="utf-8"))["pending_tx"] is None

    uninstalled = inst.cmd_uninstall(_args(prefix, tmp_path))
    assert uninstalled["status"] == "ok"
    assert uninstalled["action"] == "uninstall"
    assert uninstalled["user_profiles_preserved"] is True
    assert not os.path.lexists(prefix / inst.INSTALLED_NAME)
    assert not os.path.lexists(prefix / inst.STATE_NAME)
    assert marker.read_text(encoding="utf-8") == "keep-me\n"


def test_installer_recover_state_validation_and_error_paths(inst_env, tmp_path: Path) -> None:
    inst, _calls = inst_env
    prefix = tmp_path / "prefix"
    prefix.mkdir()
    with pytest.raises(inst.InstallError, match="No installation state found"):
        inst.cmd_recover(_args(prefix, tmp_path))

    (prefix / inst.STATE_NAME).write_text("{not-json", encoding="utf-8")
    with pytest.raises(inst.InstallError, match="Invalid installation state"):
        inst.cmd_recover(_args(prefix, tmp_path))

    (prefix / inst.STATE_NAME).write_text(json.dumps({"schema": "other.v1"}), encoding="utf-8")
    with pytest.raises(inst.InstallError, match="Unsupported or invalid installation state"):
        inst.cmd_recover(_args(prefix, tmp_path))

    v1_record = _record("0.1.1-preview.3", "a" * 64)
    _save_state(inst, prefix, _installed_state(v1_record))
    clean = inst.cmd_recover(_args(prefix, tmp_path))
    assert clean["status"] == "clean"
    assert clean["current"]["appimage_sha256"] == "a" * 64

    _save_state(
        inst,
        prefix,
        _installed_state(v1_record, pending={"kind": "mystery", "previous": None, "candidate": v1_record}),
    )
    with pytest.raises(inst.InstallError, match="Unsupported pending transaction kind"):
        inst.cmd_recover(_args(prefix, tmp_path))

    # Pending upgrade with a corrupted backup and no live AppImage must fail cleanly
    # and leave the pending transaction in place.
    v2_record = _record("0.1.1-preview.4", "b" * 64)
    _write_app(prefix / inst.BACKUP_NAME, b"tampered-backup")
    _save_state(
        inst,
        prefix,
        _installed_state(
            v1_record,
            pending={"kind": "upgrade", "previous": v1_record, "candidate": v2_record},
        ),
    )
    with pytest.raises(inst.InstallError, match="Backup AppImage failed integrity check during recovery"):
        inst.cmd_recover(_args(prefix, tmp_path))
    still_pending = json.loads((prefix / inst.STATE_NAME).read_text(encoding="utf-8"))
    assert still_pending["pending_tx"]["kind"] == "upgrade"

    # Live matching neither previous nor candidate is rejected.
    _write_app(prefix / inst.INSTALLED_NAME, b"unexpected-live")
    (prefix / inst.BACKUP_NAME).unlink()
    with pytest.raises(inst.InstallError, match="Could not recover verified previous AppImage"):
        inst.cmd_recover(_args(prefix, tmp_path))

    # Symlinked live AppImage is refused rather than followed.
    outside = tmp_path / "outside.AppImage"
    outside.write_bytes(b"appimage-v1")
    (prefix / inst.INSTALLED_NAME).unlink()
    os.symlink(outside, prefix / inst.INSTALLED_NAME)
    with pytest.raises(inst.InstallError, match="must be a regular file"):
        inst.cmd_recover(_args(prefix, tmp_path))


def test_installer_appimage_digest_and_verify_appimage_safety(tmp_path: Path) -> None:
    inst = _load("inst_linux_native", "install-linux-native.py")
    good = tmp_path / "good.AppImage"
    sha = _write_app(good, b"payload")
    assert inst.appimage_digest(good, "AppImage") == sha

    with pytest.raises(inst.InstallError, match="Missing AppImage"):
        inst.appimage_digest(tmp_path / "missing.AppImage", "AppImage")

    link = tmp_path / "link.AppImage"
    os.symlink(good, link)
    with pytest.raises(inst.InstallError, match="must be a regular file"):
        inst.appimage_digest(link, "AppImage")

    hard = tmp_path / "hard.AppImage"
    os.link(good, hard)
    with pytest.raises(inst.InstallError, match="Refusing hard-linked"):
        inst.appimage_digest(good, "AppImage")

    setuid = tmp_path / "setuid.AppImage"
    setuid.write_bytes(b"payload")
    setuid.chmod(0o4755)
    with pytest.raises(inst.InstallError, match="Refusing setuid/setgid"):
        inst.appimage_digest(setuid, "AppImage")

    # verify_appimage(extract_check=False) validates digest, staging record, and inspector.
    appimage = tmp_path / "candidate.AppImage"
    app_sha = _write_app(appimage, b"candidate-bytes")
    inspector = tmp_path / "variant1-host"
    host_sha = _write_app(inspector, b"host-bytes")
    record = tmp_path / "stage.json"
    stage = _stage("0.1.1-preview.4")
    stage["host_sha256"] = host_sha
    record.write_text(json.dumps(stage), encoding="utf-8")
    assert inst.verify_appimage(appimage, app_sha, record, inspector, extract_check=False) == stage

    with pytest.raises(inst.InstallError, match="Invalid expected SHA-256"):
        inst.verify_appimage(appimage, "not-a-digest", record, inspector, extract_check=False)
    with pytest.raises(inst.InstallError, match="SHA-256 mismatch"):
        inst.verify_appimage(appimage, "0" * 64, record, inspector, extract_check=False)
    with pytest.raises(inst.InstallError, match="Inspector digest does not match"):
        wrong_stage = {**stage, "host_sha256": "f" * 64}
        record.write_text(json.dumps(wrong_stage), encoding="utf-8")
        inst.verify_appimage(appimage, app_sha, record, inspector, extract_check=False)
    record.write_text("{broken", encoding="utf-8")
    with pytest.raises(inst.InstallError, match="Invalid staging record"):
        inst.verify_appimage(appimage, app_sha, record, inspector, extract_check=False)


def test_relative_inspector_runs_the_verified_copy(tmp_path: Path, monkeypatch) -> None:
    inst = _load("inst_linux_native", "install-linux-native.py")
    monkeypatch.chdir(tmp_path)
    image = tmp_path / "candidate.AppImage"
    sha = _write_app(image, b"appimage")
    stage = _stage("0.1.1-preview.5")
    stage["host_sha256"] = _write_app(tmp_path / "linux-verifier", b"verifier")
    record = tmp_path / "stage.json"
    record.write_text(json.dumps(stage), encoding="utf-8")
    called = []

    def fake_run(argv, **options):
        if argv[1] == "--appimage-extract":
            root = options["cwd"] / "squashfs-root"
            root.mkdir()
            (root / "AppRun").touch()
            (root / f"{inst.DESKTOP_ID}.desktop").touch()
            return subprocess.CompletedProcess(argv, 0)
        called.append(argv[0])
        reply = dict(stage, schema="variant1.installation-verification.v1", status="ok")
        return subprocess.CompletedProcess(argv, 0, stdout=json.dumps(reply).encode())

    monkeypatch.setattr(inst.subprocess, "run", fake_run)
    assert inst.verify_appimage(image, sha, record, Path("./linux-verifier")) == stage
    assert called == [str(Path.cwd() / "linux-verifier")]


def test_packager_security_checks_reject_unsafe_inputs(tmp_path: Path) -> None:
    pkg = _load("pkg_linux_appimage", "package-linux-appimage.py")
    exe = tmp_path / "tool"
    exe.write_bytes(b"stub")
    exe.chmod(0o755)
    assert pkg.check_regular_exec(exe) == exe

    link = tmp_path / "tool-link"
    os.symlink(exe, link)
    with pytest.raises(AssertionError):
        pkg.check_regular_exec(link)

    hard = tmp_path / "tool-hard"
    os.link(exe, hard)
    with pytest.raises(AssertionError):
        pkg.check_regular_exec(exe)

    setuid = tmp_path / "tool-setuid"
    setuid.write_bytes(b"stub")
    setuid.chmod(0o4755)
    with pytest.raises(AssertionError):
        pkg.check_regular_exec(setuid)

    nonexec = tmp_path / "tool-nonexec"
    nonexec.write_bytes(b"stub")
    nonexec.chmod(0o644)
    with pytest.raises(AssertionError):
        pkg.check_regular_exec(nonexec)

    root = tmp_path / "tree-ok"
    (root / "bin").mkdir(parents=True)
    (root / "bin/lib.so.1").write_bytes(b"lib")
    os.symlink("lib.so.1", root / "bin/lib.so")
    assert pkg.validate_tree_safety(root)["symlinks"] == 1

    absolute_root = tmp_path / "tree-abs"
    absolute_root.mkdir()
    os.symlink("/etc/passwd", absolute_root / "escape")
    with pytest.raises(AssertionError):
        pkg.validate_tree_safety(absolute_root)

    outside = tmp_path / "outside"
    outside.write_bytes(b"secret")
    escape_root = tmp_path / "tree-escape"
    escape_root.mkdir()
    os.symlink("../outside", escape_root / "escape")
    with pytest.raises(AssertionError):
        pkg.validate_tree_safety(escape_root)

    linked_root = tmp_path / "tree-hardlink"
    linked_root.mkdir()
    (linked_root / "a").write_bytes(b"x")
    os.link(linked_root / "a", linked_root / "b")
    with pytest.raises(AssertionError):
        pkg.validate_tree_safety(linked_root)

    setuid_root = tmp_path / "tree-setuid"
    setuid_root.mkdir()
    (setuid_root / "a").write_bytes(b"x")
    (setuid_root / "a").chmod(0o4755)
    with pytest.raises(AssertionError):
        pkg.validate_tree_safety(setuid_root)

    # build_appimage must reject a symlinked inspector path instead of resolving it first.
    staged = tmp_path / "staged"
    staged.mkdir()
    record = tmp_path / "stage.json"
    valid_stage = _stage("0.1.1-preview.4")
    record.write_text(json.dumps(valid_stage), encoding="utf-8")
    tool = tmp_path / "appimagetool"
    tool.write_bytes(b"tool")
    tool.chmod(0o755)
    with pytest.raises(AssertionError):
        pkg.build_appimage(
            staged,
            record,
            link,
            valid_stage["host_sha256"],
            valid_stage["tree_sha256"],
            tool,
            tmp_path / "out",
            SCRIPTS.parent,
        )
    assert not os.path.lexists(tmp_path / "out")

"""User-space Linux AppImage installer, upgrader, rollback, recovery, and uninstaller.

Every mutating command journals a ``pending_tx`` record before touching the live
AppImage.  ``recover`` always restores the pre-transaction state recorded there:

* An interrupted upgrade is rolled back to the previous live AppImage and the staged
  candidate is discarded.  If the crash happened after the candidate was already moved
  into place (``upgrade_after_replace``), the new live AppImage is moved aside to the
  candidate slot, the verified backup is moved back to live, and the discarded
  candidate is removed.
* An interrupted rollback is completed: the previous backup is restored to live and the
  displaced AppImage is preserved as ``returned``.  This is idempotent when the backup
  was already moved into live before the state write.
* An interrupted install (``install_after_replace``) is rolled forward from the verified
  candidate because there is no prior installation to roll back to.

Crash simulation hooks: install/upgrade ``--cancel-at``, install ``--interrupt-at
install_after_replace``, upgrade ``--interrupt-at upgrade_after_backup|upgrade_after_replace``,
and rollback ``--interrupt-at rollback_after_aside``.
"""

from __future__ import annotations

import argparse
import ctypes
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile


DESKTOP_ID = "variant1-native"
INSTALLED_NAME = "VARIANT-1-Native.AppImage"
BACKUP_NAME = "VARIANT-1-Native.previous.AppImage"
CANDIDATE_NAME = "VARIANT-1-Native.candidate.AppImage"
RETURNED_NAME = "VARIANT-1-Native.returned.AppImage"
STATE_NAME = ".install-state.json"
APP_SUBDIR = Path("usr/lib/variant1")
ICON_SIZES = (16, 32, 64, 256, 1024)

# Linux x86_64 renameat2 syscall constants
SYS_RENAMEAT2_X86_64 = 316
AT_FDCWD = -100
RENAME_NOREPLACE = 1

_LIBC = ctypes.CDLL(None, use_errno=True)
_SYSCALL = _LIBC.syscall
_SYSCALL.restype = ctypes.c_long


class InstallError(RuntimeError):
    pass


class CancelledError(InstallError):
    pass


def sha256_file(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def _is_sha256(value: object) -> bool:
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) is not None


def _require_sha256(value: object, label: str = "expected SHA-256") -> str:
    if not _is_sha256(value):
        raise InstallError(f"Invalid {label}: {value}")
    assert isinstance(value, str)
    return value


def _validate_app_record(value: object, label: str) -> dict:
    if not isinstance(value, dict) or not _is_sha256(value.get("appimage_sha256")):
        raise InstallError(f"Invalid {label} record in installation state")
    if not isinstance(value.get("version"), str) or not value["version"]:
        raise InstallError(f"Invalid {label} record in installation state")
    return value


def _app_record(stage: dict, appimage_sha256: str) -> dict:
    return {
        "version": stage["version"],
        "appimage_sha256": appimage_sha256,
        "tree_sha256": stage["tree_sha256"],
        "host_sha256": stage["host_sha256"],
        "worker_sha256": stage["worker_sha256"],
        "worker_contract_sha256": stage["worker_contract_sha256"],
        "managed_browser_sha256": stage.get("managed_browser_sha256"),
    }


def appimage_digest(path: Path, label: str) -> str:
    """Verify that an AppImage is a regular, non-hard-linked, non-setuid file and hash it."""
    try:
        info = path.lstat()
    except FileNotFoundError as exc:
        raise InstallError(f"Missing {label}: {path}") from exc
    if not stat.S_ISREG(info.st_mode):
        raise InstallError(f"{label} must be a regular file: {path}")
    if info.st_nlink != 1:
        raise InstallError(f"Refusing hard-linked {label}: {path}")
    if (info.st_mode & 0o6000) != 0:
        raise InstallError(f"Refusing setuid/setgid {label}: {path}")
    return sha256_file(path)


def move_exclusive(source: Path, destination: Path) -> None:
    """Atomically move source -> destination using Linux renameat2(RENAME_NOREPLACE)."""
    assert source.is_absolute() and destination.is_absolute()
    assert source.parent.resolve(strict=True) == source.parent
    assert destination.parent.resolve(strict=True) == destination.parent
    inode = source.lstat().st_ino
    rc = _SYSCALL(
        ctypes.c_long(SYS_RENAMEAT2_X86_64),
        ctypes.c_int(AT_FDCWD),
        ctypes.c_char_p(os.fsencode(source)),
        ctypes.c_int(AT_FDCWD),
        ctypes.c_char_p(os.fsencode(destination)),
        ctypes.c_uint(RENAME_NOREPLACE),
    )
    if rc != 0:
        err = ctypes.get_errno()
        raise OSError(err, f"renameat2(RENAME_NOREPLACE): {os.strerror(err)}", str(source), None, str(destination))
    assert not os.path.lexists(source) and destination.lstat().st_ino == inode


def atomic_write_json(path: Path, payload: dict) -> None:
    data = (json.dumps(payload, indent=2, sort_keys=True) + "\n").encode("utf-8")
    fd, tmp_name = tempfile.mkstemp(prefix=".state-", dir=path.parent)
    tmp = Path(tmp_name)
    try:
        with os.fdopen(fd, "wb") as stream:
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        os.chmod(tmp, 0o600)
        os.replace(tmp, path)
    except BaseException:
        tmp.unlink(missing_ok=True)
        raise


def read_state(prefix: Path) -> dict | None:
    path = prefix / STATE_NAME
    if not os.path.lexists(path):
        return None
    try:
        payload = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise InstallError(f"Invalid installation state: {exc}") from exc
    if not isinstance(payload, dict) or payload.get("schema") != "variant1.linux-install-state.v1":
        raise InstallError("Unsupported or invalid installation state")
    return payload


def verify_appimage(
    appimage: Path,
    expected_sha256: str,
    record: Path,
    inspector: Path,
    *,
    extract_check: bool = True,
) -> dict:
    expected_sha256 = _require_sha256(expected_sha256)
    inspector = inspector.absolute()
    actual_sha = appimage_digest(appimage, "AppImage")
    if actual_sha != expected_sha256:
        raise InstallError(f"AppImage SHA-256 mismatch: expected {expected_sha256}, got {actual_sha}")

    record_info = record.lstat() if os.path.lexists(record) else None
    if record_info is None or not stat.S_ISREG(record_info.st_mode) or record_info.st_size > 16384:
        raise InstallError("Invalid staging record")
    inspector_info = inspector.lstat() if os.path.lexists(inspector) else None
    if (
        inspector_info is None
        or not stat.S_ISREG(inspector_info.st_mode)
        or not os.access(inspector, os.X_OK)
    ):
        raise InstallError("Inspector must be an executable regular file")
    try:
        stage = json.loads(record.read_bytes())
    except (OSError, json.JSONDecodeError) as exc:
        raise InstallError(f"Invalid staging record: {exc}") from exc
    if (
        not isinstance(stage, dict)
        or stage.get("schema") != "variant1.installation-stage.v1"
        or stage.get("status") != "staged"
    ):
        raise InstallError("Invalid staging record")
    if stage.get("platform") != "linux" or stage.get("arch") != "x86_64":
        raise InstallError("Staging record is not for linux-x86_64")
    if not _is_sha256(stage.get("host_sha256")):
        raise InstallError("Invalid staging record")
    if sha256_file(inspector) != stage["host_sha256"]:
        raise InstallError("Inspector digest does not match staging record")

    if extract_check:
        base_tmp = os.environ.get("TMPDIR") or os.environ.get("TMP") or None
        with tempfile.TemporaryDirectory(prefix="v1-verify-appimage-", dir=base_tmp) as work_raw:
            work = Path(work_raw).resolve(strict=True)
            # Extract via a private executable copy so callers never rely on writable source flags
            tmp_copy = work / "check.AppImage"
            shutil.copyfile(appimage, tmp_copy)
            os.chmod(tmp_copy, 0o700)
            ex = subprocess.run(
                [str(tmp_copy), "--appimage-extract"],
                cwd=work,
                env={"PATH": "/usr/bin:/bin", "HOME": str(work)},
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                timeout=300,
            )
            if ex.returncode != 0:
                raise InstallError(f"AppImage extraction failed: {ex.stderr[-400:]}")
            app_root = work / "squashfs-root" / APP_SUBDIR
            res = subprocess.run(
                [str(inspector), "--verify-installation", str(app_root), "--record", str(record)],
                stdin=subprocess.DEVNULL,
                capture_output=True,
                timeout=300,
            )
            if res.returncode != 0:
                raise InstallError(f"Staged tree verification failed: {res.stdout.decode(errors='replace')[:300]}")
            verified = json.loads(res.stdout)
            expected = {**stage, "schema": "variant1.installation-verification.v1", "status": "ok"}
            if verified != expected:
                raise InstallError("Verification output did not match staging record")
            if not (work / "squashfs-root" / "AppRun").is_file():
                raise InstallError("Missing AppRun inside AppImage")
            if not (work / "squashfs-root" / f"{DESKTOP_ID}.desktop").is_file():
                raise InstallError("Missing .desktop file inside AppImage")
    return stage


def _quote_desktop_exec(path: Path) -> str:
    """Quote an executable path per the freedesktop.org Desktop Entry Exec spec."""
    text = str(path).replace("%", "%%")
    text = text.replace("\\", "\\\\").replace('"', '\\"').replace("`", "\\`").replace("$", "\\$")
    return f'"{text}"'


def render_installed_desktop_entry(appimage_path: Path, version: str) -> str:
    exec_cmd = f"{_quote_desktop_exec(appimage_path)} %U"
    return "\n".join([
        "[Desktop Entry]",
        "Type=Application",
        "Name=VARIANT-1",
        "GenericName=AI Workspace",
        "Comment=Native VARIANT-1 desktop with isolated CPython execution",
        f"TryExec={appimage_path}",
        f"Exec={exec_cmd}",
        f"Icon={DESKTOP_ID}",
        "Terminal=false",
        "Categories=Development;",
        "StartupNotify=true",
        "StartupWMClass=variant1.native",
        f"X-VARIANT1-Version={version}",
        "",
    ])


def _refresh_desktop_caches(xdg_data_home: Path) -> None:
    update_db = shutil.which("update-desktop-database")
    apps_dir = xdg_data_home / "applications"
    if update_db and apps_dir.is_dir():
        subprocess.run([update_db, str(apps_dir)], stdin=subprocess.DEVNULL, capture_output=True)
    icon_cache = shutil.which("gtk-update-icon-cache")
    hicolor = xdg_data_home / "icons" / "hicolor"
    if icon_cache and hicolor.is_dir():
        subprocess.run([icon_cache, "-f", "-t", str(hicolor)], stdin=subprocess.DEVNULL, capture_output=True)


def install_desktop_integration(
    appimage_path: Path,
    version: str,
    xdg_data_home: Path,
    bin_dir: Path,
) -> dict:
    apps_dir = xdg_data_home / "applications"
    apps_dir.mkdir(mode=0o755, parents=True, exist_ok=True)
    desktop_path = apps_dir / f"{DESKTOP_ID}.desktop"
    content = render_installed_desktop_entry(appimage_path, version)
    fd, tmp_name = tempfile.mkstemp(prefix=".variant1-", suffix=".desktop", dir=apps_dir)
    tmp = Path(tmp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as stream:
            stream.write(content)
            stream.flush()
            os.fsync(stream.fileno())
        os.chmod(tmp, 0o644)
        validator = shutil.which("desktop-file-validate")
        if validator:
            subprocess.run([validator, str(tmp)], check=True, stdin=subprocess.DEVNULL, capture_output=True)
        os.replace(tmp, desktop_path)
    except BaseException:
        tmp.unlink(missing_ok=True)
        raise

    # Extract icons from the verified AppImage so integration is fully self-contained
    installed_icons: list[str] = []
    base_tmp = os.environ.get("TMPDIR") or os.environ.get("TMP") or None
    with tempfile.TemporaryDirectory(prefix="v1-icons-", dir=base_tmp) as work_raw:
        work = Path(work_raw).resolve(strict=True)
        subprocess.run(
            [str(appimage_path), "--appimage-extract", "usr/share/icons/hicolor"],
            cwd=work,
            env={"PATH": "/usr/bin:/bin", "HOME": str(work)},
            check=True,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            timeout=120,
        )
        for size in ICON_SIZES:
            src = work / f"squashfs-root/usr/share/icons/hicolor/{size}x{size}/apps/{DESKTOP_ID}.png"
            if src.is_file():
                dst_dir = xdg_data_home / f"icons/hicolor/{size}x{size}/apps"
                dst_dir.mkdir(mode=0o755, parents=True, exist_ok=True)
                dst = dst_dir / f"{DESKTOP_ID}.png"
                shutil.copyfile(src, dst)
                os.chmod(dst, 0o644)
                installed_icons.append(str(dst))

    bin_dir.mkdir(mode=0o755, parents=True, exist_ok=True)
    launcher = bin_dir / DESKTOP_ID
    tmp_link = bin_dir / f".{DESKTOP_ID}.tmp-{os.getpid()}"
    tmp_link.unlink(missing_ok=True)
    os.symlink(str(appimage_path), tmp_link)
    os.replace(tmp_link, launcher)

    _refresh_desktop_caches(xdg_data_home)
    return {
        "desktop_file": str(desktop_path),
        "launcher": str(launcher),
        "icons": installed_icons,
    }


def remove_desktop_integration(xdg_data_home: Path, bin_dir: Path) -> list[str]:
    removed: list[str] = []
    for path in (
        xdg_data_home / "applications" / f"{DESKTOP_ID}.desktop",
        bin_dir / DESKTOP_ID,
        *(
            xdg_data_home / f"icons/hicolor/{size}x{size}/apps/{DESKTOP_ID}.png"
            for size in ICON_SIZES
        ),
    ):
        if os.path.lexists(path):
            path.unlink()
            removed.append(str(path))
    _refresh_desktop_caches(xdg_data_home)
    return removed


def _interrupt_move_and_exit(source: Path, destination: Path, cwd: Path) -> subprocess.CompletedProcess[bytes]:
    return subprocess.run(
        [
            sys.executable,
            "-I",
            "-B",
            "-c",
            (
                "import ctypes, os, sys; "
                "rc = ctypes.CDLL(None, use_errno=True).syscall("
                "ctypes.c_long(316), ctypes.c_int(-100), ctypes.c_char_p(os.fsencode(sys.argv[1])), "
                "ctypes.c_int(-100), ctypes.c_char_p(os.fsencode(sys.argv[2])), ctypes.c_uint(1)); "
                "assert rc == 0; os._exit(23)"
            ),
            str(source),
            str(destination),
        ],
        cwd=cwd,
        timeout=20,
    )


def cmd_install(args: argparse.Namespace) -> dict:
    prefix = args.prefix.resolve()
    prefix.mkdir(mode=0o755, parents=True, exist_ok=True)
    live = prefix / INSTALLED_NAME
    if os.path.lexists(live):
        raise InstallError(f"Installation already exists at {live}; use upgrade instead")
    if args.cancel_at == "before_prepare":
        raise CancelledError("Cancelled before preparation")
    sha256 = _require_sha256(args.sha256)
    stage = verify_appimage(args.appimage, sha256, args.record, args.host)
    if args.cancel_at == "after_prepare":
        raise CancelledError("Cancelled after verification")
    candidate = prefix / CANDIDATE_NAME
    candidate.unlink(missing_ok=True)
    shutil.copyfile(args.appimage, candidate)
    os.chmod(candidate, 0o755)
    if appimage_digest(candidate, "Copied AppImage") != sha256:
        candidate.unlink(missing_ok=True)
        raise InstallError("Copied AppImage digest mismatch")
    if args.cancel_at == "before_replace":
        candidate.unlink(missing_ok=True)
        raise CancelledError("Cancelled before live activation")
    next_current = _app_record(stage, sha256)
    state = {
        "schema": "variant1.linux-install-state.v1",
        "status": "installing",
        "current": None,
        "previous": None,
        "integration": None,
        "pending_tx": {"kind": "install", "previous": None, "candidate": next_current},
    }
    atomic_write_json(prefix / STATE_NAME, state)
    if getattr(args, "interrupt_at", None) == "install_after_replace":
        proc = _interrupt_move_and_exit(candidate, live, prefix)
        raise InstallError(f"Simulated install interruption exited with code {proc.returncode}")
    move_exclusive(candidate, live)
    integration = install_desktop_integration(live, str(stage["version"]), args.xdg_data_home, args.bin_dir)
    state["status"] = "installed"
    state["current"] = next_current
    state["integration"] = integration
    state["pending_tx"] = None
    atomic_write_json(prefix / STATE_NAME, state)
    return {"action": "install", "status": "ok", "live": str(live), **state}


def cmd_upgrade(args: argparse.Namespace) -> dict:
    prefix = args.prefix.resolve()
    live = prefix / INSTALLED_NAME
    backup = prefix / BACKUP_NAME
    candidate = prefix / CANDIDATE_NAME
    state = read_state(prefix)
    if state is None or state.get("pending_tx") is not None:
        raise InstallError("No clean installed state available; run recover first")
    current = _validate_app_record(state.get("current"), "current")
    if appimage_digest(live, "current live AppImage") != current["appimage_sha256"]:
        raise InstallError("Current live AppImage failed integrity check")
    if args.cancel_at == "before_prepare":
        raise CancelledError("Cancelled before upgrade preparation")
    sha256 = _require_sha256(args.sha256)
    stage = verify_appimage(args.appimage, sha256, args.record, args.host)
    if args.cancel_at == "after_prepare":
        raise CancelledError("Cancelled after upgrade verification")

    candidate.unlink(missing_ok=True)
    shutil.copyfile(args.appimage, candidate)
    os.chmod(candidate, 0o755)
    if appimage_digest(candidate, "Staged candidate AppImage") != sha256:
        candidate.unlink(missing_ok=True)
        raise InstallError("Staged candidate AppImage digest mismatch")
    if args.cancel_at == "before_replace":
        candidate.unlink(missing_ok=True)
        raise CancelledError("Cancelled before live replacement")

    next_current = _app_record(stage, sha256)
    state["pending_tx"] = {
        "kind": "upgrade",
        "previous": current,
        "candidate": next_current,
    }
    atomic_write_json(prefix / STATE_NAME, state)

    # Retain only the immediately preceding backup once superseded
    backup.unlink(missing_ok=True)

    if args.interrupt_at == "upgrade_after_backup":
        proc = _interrupt_move_and_exit(live, backup, prefix)
        raise InstallError(f"Simulated upgrade interruption exited with code {proc.returncode}")

    move_exclusive(live, backup)
    if args.interrupt_at == "upgrade_after_replace":
        proc = _interrupt_move_and_exit(candidate, live, prefix)
        raise InstallError(f"Simulated upgrade interruption exited with code {proc.returncode}")
    try:
        move_exclusive(candidate, live)
        if appimage_digest(live, "Activated AppImage") != sha256:
            raise InstallError("Activated AppImage digest mismatch")
    except BaseException:
        restored = False
        try:
            if os.path.lexists(live) and not os.path.lexists(candidate):
                move_exclusive(live, candidate)
            if not os.path.lexists(live) and os.path.lexists(backup):
                move_exclusive(backup, live)
                restored = appimage_digest(live, "Restored live AppImage") == current["appimage_sha256"]
        except Exception:
            restored = False
        if restored:
            candidate.unlink(missing_ok=True)
            state["pending_tx"] = None
            state["previous"] = None
            atomic_write_json(prefix / STATE_NAME, state)
        raise

    integration = install_desktop_integration(live, str(stage["version"]), args.xdg_data_home, args.bin_dir)
    state["previous"] = current
    state["current"] = next_current
    state["integration"] = integration
    state["pending_tx"] = None
    atomic_write_json(prefix / STATE_NAME, state)
    return {"action": "upgrade", "status": "ok", "live": str(live), "backup": str(backup), **state}


def cmd_rollback(args: argparse.Namespace) -> dict:
    prefix = args.prefix.resolve()
    live = prefix / INSTALLED_NAME
    backup = prefix / BACKUP_NAME
    returned = prefix / RETURNED_NAME
    state = read_state(prefix)
    if state is None or state.get("pending_tx") is not None:
        raise InstallError("No clean state available for rollback; run recover first")
    current = _validate_app_record(state.get("current"), "current")
    prev = state.get("previous")
    if not prev or not backup.is_file():
        raise InstallError("No verified previous AppImage available for rollback")
    prev = _validate_app_record(prev, "previous")
    if appimage_digest(backup, "Previous backup AppImage") != prev["appimage_sha256"]:
        raise InstallError("Previous backup AppImage failed integrity check")
    if appimage_digest(live, "Current live AppImage") != current["appimage_sha256"]:
        raise InstallError("Current live AppImage failed integrity check")
    returned.unlink(missing_ok=True)
    state["pending_tx"] = {
        "kind": "rollback",
        "previous": prev,
        "candidate": current,
    }
    atomic_write_json(prefix / STATE_NAME, state)

    if args.interrupt_at == "rollback_after_aside":
        proc = _interrupt_move_and_exit(live, returned, prefix)
        raise InstallError(f"Simulated rollback interruption exited with code {proc.returncode}")

    move_exclusive(live, returned)
    move_exclusive(backup, live)
    if appimage_digest(live, "Rolled back live AppImage") != prev["appimage_sha256"]:
        raise InstallError("Rolled back AppImage failed digest verification; run recover")
    integration = install_desktop_integration(live, str(prev["version"]), args.xdg_data_home, args.bin_dir)
    state["current"] = prev
    state["previous"] = None
    state["integration"] = integration
    state["pending_tx"] = None
    atomic_write_json(prefix / STATE_NAME, state)
    return {"action": "rollback", "status": "ok", "live": str(live), "returned": str(returned), **state}


def cmd_recover(args: argparse.Namespace) -> dict:
    prefix = args.prefix.resolve()
    live = prefix / INSTALLED_NAME
    backup = prefix / BACKUP_NAME
    candidate = prefix / CANDIDATE_NAME
    returned = prefix / RETURNED_NAME
    state = read_state(prefix)
    if state is None:
        raise InstallError("No installation state found")
    tx = state.get("pending_tx")
    if tx is None:
        return {"action": "recover", "status": "clean", "live": str(live), "current": state.get("current")}
    if not isinstance(tx, dict):
        raise InstallError("Invalid pending transaction state")
    kind = tx.get("kind")
    if kind not in ("install", "upgrade", "rollback"):
        raise InstallError(f"Unsupported pending transaction kind: {kind!r}")
    candidate_meta = _validate_app_record(tx.get("candidate"), "pending candidate")

    if kind == "install":
        # No prior installation exists, so finish activating the verified candidate.
        cand_sha = candidate_meta["appimage_sha256"]
        if os.path.lexists(live):
            if appimage_digest(live, "Installed live AppImage") != cand_sha:
                raise InstallError("Could not recover verified candidate AppImage")
            candidate.unlink(missing_ok=True)
        else:
            if not os.path.lexists(candidate) or appimage_digest(candidate, "Staged candidate AppImage") != cand_sha:
                raise InstallError("Could not recover verified candidate AppImage")
            move_exclusive(candidate, live)
            if appimage_digest(live, "Recovered live AppImage") != cand_sha:
                raise InstallError("Recovered candidate AppImage failed digest verification")
        integration = install_desktop_integration(live, str(candidate_meta["version"]), args.xdg_data_home, args.bin_dir)
        state["status"] = "installed"
        state["current"] = candidate_meta
        state["previous"] = None
        state["integration"] = integration
        state["pending_tx"] = None
        atomic_write_json(prefix / STATE_NAME, state)
        return {
            "action": "recover",
            "recovered_from": "install",
            "status": "ok",
            "live": str(live),
            "returned_preserved": returned.is_file(),
            **state,
        }

    prev = _validate_app_record(tx.get("previous"), "pending previous")
    prev_sha = prev["appimage_sha256"]
    cand_sha = candidate_meta["appimage_sha256"]

    def check_backup() -> None:
        if not os.path.lexists(backup) or appimage_digest(backup, "Backup AppImage") != prev_sha:
            raise InstallError("Backup AppImage failed integrity check during recovery")

    live_sha = appimage_digest(live, "live AppImage") if os.path.lexists(live) else None
    if live_sha is None:
        check_backup()
        move_exclusive(backup, live)
        live_sha = appimage_digest(live, "Recovered live AppImage")
    if live_sha != prev_sha:
        if live_sha == cand_sha and kind == "upgrade":
            # Crash after candidate->live but before the state commit: roll back to the
            # verified previous AppImage, using the candidate slot as atomic staging.
            check_backup()
            candidate.unlink(missing_ok=True)
            move_exclusive(live, candidate)
            move_exclusive(backup, live)
            if appimage_digest(live, "Recovered live AppImage") != prev_sha:
                raise InstallError("Recovered previous AppImage failed digest verification")
        elif live_sha == cand_sha and kind == "rollback":
            # Crash after journaling but before live->returned: finish the rollback.
            check_backup()
            if os.path.lexists(returned):
                raise InstallError("Refusing to overwrite preserved returned AppImage during recovery")
            move_exclusive(live, returned)
            move_exclusive(backup, live)
            if appimage_digest(live, "Recovered live AppImage") != prev_sha:
                raise InstallError("Recovered previous AppImage failed digest verification")
        else:
            raise InstallError("Could not recover verified previous AppImage")

    if kind == "upgrade":
        candidate.unlink(missing_ok=True)
        if not os.path.lexists(backup):
            state["previous"] = None
    integration = install_desktop_integration(live, str(prev["version"]), args.xdg_data_home, args.bin_dir)
    state["status"] = "installed"
    state["current"] = prev
    if kind == "rollback":
        state["previous"] = None
    state["integration"] = integration
    state["pending_tx"] = None
    atomic_write_json(prefix / STATE_NAME, state)
    return {
        "action": "recover",
        "recovered_from": kind,
        "status": "ok",
        "live": str(live),
        "returned_preserved": returned.is_file(),
        **state,
    }


def cmd_uninstall(args: argparse.Namespace) -> dict:
    prefix = args.prefix.resolve()
    removed_files: list[str] = []
    for name in (INSTALLED_NAME, BACKUP_NAME, CANDIDATE_NAME, RETURNED_NAME, STATE_NAME):
        path = prefix / name
        if os.path.lexists(path):
            path.unlink()
            removed_files.append(str(path))
    removed_integration = remove_desktop_integration(args.xdg_data_home, args.bin_dir)
    return {
        "action": "uninstall",
        "status": "ok",
        "removed_files": removed_files,
        "removed_integration": removed_integration,
        "user_profiles_preserved": True,
    }


def cmd_status(args: argparse.Namespace) -> dict:
    prefix = args.prefix.resolve()
    state = read_state(prefix)
    live = prefix / INSTALLED_NAME
    return {
        "installed": live.is_file(),
        "live_sha256": sha256_file(live) if live.is_file() else None,
        "backup_present": (prefix / BACKUP_NAME).is_file(),
        "desktop_file_present": (args.xdg_data_home / "applications" / f"{DESKTOP_ID}.desktop").is_file(),
        "launcher_present": os.path.lexists(args.bin_dir / DESKTOP_ID),
        "state": state,
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    def add_common(p: argparse.ArgumentParser) -> None:
        p.add_argument("--prefix", type=Path, required=True)
        p.add_argument(
            "--xdg-data-home",
            type=Path,
            default=Path(os.environ.get("XDG_DATA_HOME", str(Path.home() / ".local/share"))),
        )
        p.add_argument("--bin-dir", type=Path, default=Path.home() / ".local/bin")

    for name in ("install", "upgrade"):
        p = sub.add_parser(name)
        add_common(p)
        p.add_argument("--appimage", type=Path, required=True)
        p.add_argument("--sha256", required=True)
        p.add_argument("--record", type=Path, required=True)
        p.add_argument("--host", type=Path, required=True)
        p.add_argument("--cancel-at", choices=("before_prepare", "after_prepare", "before_replace"))
        if name == "install":
            p.add_argument("--interrupt-at", choices=("install_after_replace",))
        else:
            p.add_argument("--interrupt-at", choices=("upgrade_after_backup", "upgrade_after_replace"))

    rb = sub.add_parser("rollback")
    add_common(rb)
    rb.add_argument("--interrupt-at", choices=("rollback_after_aside",))

    for name in ("recover", "uninstall", "status"):
        p = sub.add_parser(name)
        add_common(p)

    args = parser.parse_args()
    handlers = {
        "install": cmd_install,
        "upgrade": cmd_upgrade,
        "rollback": cmd_rollback,
        "recover": cmd_recover,
        "uninstall": cmd_uninstall,
        "status": cmd_status,
    }
    try:
        result = handlers[args.command](args)
    except CancelledError as exc:
        print(json.dumps({"action": args.command, "status": "cancelled", "reason": str(exc)}))
        sys.exit(3)
    except (InstallError, OSError) as exc:
        print(json.dumps({"action": args.command, "status": "error", "reason": str(exc)}))
        sys.exit(2)
    print(json.dumps(result, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()

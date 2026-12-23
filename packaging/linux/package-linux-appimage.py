"""Package a verified flat Linux native application directory into an AppImage."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import stat
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[2]
DESKTOP_ID = "variant1-native"
ICON_SIZES = (16, 32, 64, 256, 1024)
APP_SUBDIR = Path("usr/lib/variant1")
DESKTOP_EXE = Path("variant1-desktop")
HOST_EXE = Path("bin/variant1-host")
WORKER_EXE = Path("bin/variant1-worker")


def sha256_file(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def check_regular_exec(path: Path) -> Path:
    assert path.is_absolute(), f"Expected absolute path: {path}"
    info = path.lstat()
    assert stat.S_ISREG(info.st_mode), f"Expected regular file: {path}"
    assert path.resolve(strict=True) == path, f"Unexpected symlink component: {path}"
    assert info.st_nlink == 1, f"Unexpected hard link count: {path}"
    assert (info.st_mode & 0o6000) == 0, f"Unexpected setuid/setgid bit: {path}"
    assert os.access(path, os.X_OK), f"Expected executable: {path}"
    return path


def verify_staged_dir(inspector: Path, record: Path, app_dir: Path, expected_stage: dict) -> dict:
    assert sha256_file(inspector) == expected_stage["host_sha256"], "Inspector digest mismatch"
    assert json.loads(record.read_bytes()) == expected_stage, "Stage record changed"
    result = subprocess.run(
        [str(inspector), "--verify-installation", str(app_dir), "--record", str(record)],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        timeout=300,
    )
    assert result.returncode == 0 and not result.stderr, (
        f"Installation verification failed: rc={result.returncode} "
        f"stdout={result.stdout.decode(errors='replace')[:300]} "
        f"stderr={result.stderr.decode(errors='replace')[:300]}"
    )
    report = json.loads(result.stdout)
    expected = {**expected_stage, "schema": "variant1.installation-verification.v1", "status": "ok"}
    assert report == expected, f"Verification report mismatch: {report}"
    return report


def validate_tree_safety(root: Path) -> dict[str, int]:
    resolved_root = root.resolve(strict=True)
    entries = 0
    symlinks = 0
    for item in sorted(resolved_root.rglob("*"), key=lambda p: p.relative_to(resolved_root).as_posix()):
        info = item.lstat()
        assert (info.st_mode & 0o6000) == 0, f"Refusing setuid/setgid entry: {item}"
        if stat.S_ISLNK(info.st_mode):
            target = os.readlink(item)
            assert target and not os.path.isabs(target), f"Refusing absolute symlink: {item} -> {target}"
            assert item.resolve(strict=True).is_relative_to(resolved_root), f"Escaping symlink: {item}"
            symlinks += 1
        elif stat.S_ISREG(info.st_mode):
            assert info.st_nlink == 1, f"Refusing hard-linked file: {item}"
        elif not stat.S_ISDIR(info.st_mode):
            raise AssertionError(f"Unsupported entry type in AppDir: {item}")
        entries += 1
    return {"entries": entries, "symlinks": symlinks}


def render_appdir_desktop_entry(version: str) -> str:
    return "\n".join([
        "[Desktop Entry]",
        "Type=Application",
        "Name=VARIANT-1",
        "GenericName=AI Workspace",
        "Comment=Native VARIANT-1 desktop with isolated CPython execution",
        "Exec=AppRun %U",
        f"Icon={DESKTOP_ID}",
        "Terminal=false",
        "Categories=Development;",
        "StartupNotify=true",
        "StartupWMClass=variant1.native",
        f"X-VARIANT1-Version={version}",
        "",
    ])


def render_apprun() -> str:
    return "\n".join([
        "#!/bin/sh",
        "set -eu",
        'APPDIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)',
        f'DESKTOP="$APPDIR/{APP_SUBDIR.as_posix()}/{DESKTOP_EXE.as_posix()}"',
        'exec "$DESKTOP" "$@"',
        "",
    ])


def appimage_filename(version: str, tree_sha256: str) -> str:
    assert version and all(c.isalnum() or c in ".-+" for c in version), f"Invalid version: {version}"
    assert re.fullmatch(r"[0-9a-f]{64}", tree_sha256), f"Invalid tree digest: {tree_sha256}"
    return f"VARIANT-1-native-{version}-x86_64-{tree_sha256[:16]}.AppImage"


def populate_appdir(
    appdir: Path,
    staged_app: Path,
    version: str,
    checkout: Path,
) -> None:
    appdir.mkdir(mode=0o755)
    target_app = appdir / APP_SUBDIR
    target_app.parent.mkdir(mode=0o755, parents=True)
    shutil.copytree(staged_app, target_app, symlinks=True)
    # AppImage squashfs payload should be world-readable inside the read-only image
    for item in [target_app, *target_app.rglob("*")]:
        info = item.lstat()
        if stat.S_ISDIR(info.st_mode):
            os.chmod(item, 0o755)
        elif stat.S_ISREG(info.st_mode):
            os.chmod(item, 0o755 if (info.st_mode & 0o111) else 0o644)

    apprun = appdir / "AppRun"
    apprun.write_text(render_apprun(), encoding="utf-8")
    os.chmod(apprun, 0o755)

    desktop_file = appdir / f"{DESKTOP_ID}.desktop"
    desktop_file.write_text(render_appdir_desktop_entry(version), encoding="utf-8")
    os.chmod(desktop_file, 0o644)
    validator = shutil.which("desktop-file-validate")
    if validator:
        subprocess.run([validator, str(desktop_file)], check=True, stdin=subprocess.DEVNULL)

    tray_dir = checkout / "assets" / "tray"
    for size in ICON_SIZES:
        src_icon = tray_dir / f"icon_{size}.png"
        assert src_icon.is_file(), f"Missing icon: {src_icon}"
        dst_dir = appdir / f"usr/share/icons/hicolor/{size}x{size}/apps"
        dst_dir.mkdir(mode=0o755, parents=True)
        dst_icon = dst_dir / f"{DESKTOP_ID}.png"
        shutil.copyfile(src_icon, dst_icon)
        os.chmod(dst_icon, 0o644)

    top_icon = appdir / f"{DESKTOP_ID}.png"
    shutil.copyfile(tray_dir / "icon_256.png", top_icon)
    os.chmod(top_icon, 0o644)
    os.symlink(f"{DESKTOP_ID}.png", appdir / ".DirIcon")


def build_appimage(
    staged_app: Path,
    record: Path,
    inspector: Path,
    host_sha256: str,
    tree_sha256: str,
    appimagetool: Path,
    out_dir: Path,
    checkout: Path,
    *,
    compression: str = "zstd",
    runtime_file: Path | None = None,
) -> dict:
    assert sys.platform == "linux" and platform.machine().lower() in ("x86_64", "amd64")
    for path in (staged_app, record, inspector, appimagetool, out_dir):
        assert path.is_absolute(), f"Expected absolute path: {path}"
    staged_app = staged_app.resolve(strict=True)
    record = record.resolve(strict=True)
    inspector = check_regular_exec(inspector)
    appimagetool = check_regular_exec(appimagetool)
    checkout = checkout.resolve(strict=True)
    assert out_dir.parent.resolve(strict=True).is_dir()
    assert not os.path.lexists(out_dir), f"Output directory already exists: {out_dir}"

    stage = json.loads(record.read_bytes())
    assert stage["schema"] == "variant1.installation-stage.v1" and stage["status"] == "staged"
    assert stage["platform"] == "linux" and stage["arch"] == "x86_64"
    assert stage["desktop_verified"] is True
    assert stage["host_sha256"] == host_sha256 and stage["tree_sha256"] == tree_sha256
    verify_staged_dir(inspector, record, staged_app, stage)

    version = str(stage["version"])
    filename = appimage_filename(version, tree_sha256)
    base_tmp = os.environ.get("TMPDIR") or os.environ.get("TMP") or None

    with tempfile.TemporaryDirectory(prefix="v1-appimage-", dir=base_tmp) as work_raw:
        work = Path(work_raw).resolve(strict=True)
        appdir = work / "VARIANT-1-Native.AppDir"
        populate_appdir(appdir, staged_app, version, checkout)
        safety = validate_tree_safety(appdir)

        built_image = work / filename
        env = {
            **os.environ,
            "ARCH": "x86_64",
            "APPIMAGE_EXTRACT_AND_RUN": "1",
            "SOURCE_DATE_EPOCH": "0",
        }
        cmd = [
            str(appimagetool),
            "--appimage-extract-and-run",
            "--no-appstream",
            "--comp",
            compression,
            str(appdir),
            str(built_image),
        ]
        if runtime_file is not None:
            cmd[2:2] = ["--runtime-file", str(runtime_file.resolve(strict=True))]
        proc = subprocess.run(cmd, env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=600)
        if proc.returncode != 0:
            raise RuntimeError(
                f"appimagetool failed (rc={proc.returncode}):\n"
                f"stdout={proc.stdout[-1200:]}\nstderr={proc.stderr[-1200:]}"
            )
        assert built_image.is_file()
        os.chmod(built_image, 0o755)
        image_sha = sha256_file(built_image)
        image_bytes = built_image.stat().st_size

        # Round-trip extraction verification (works even without FUSE)
        extract_cwd = work / "extract-check"
        extract_cwd.mkdir(mode=0o700)
        ex = subprocess.run(
            [str(built_image), "--appimage-extract"],
            cwd=extract_cwd,
            env={"PATH": "/usr/bin:/bin", "HOME": str(work)},
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=300,
        )
        assert ex.returncode == 0, f"AppImage extract failed: {ex.stderr[-600:]}"
        extracted_root = extract_cwd / "squashfs-root"
        assert extracted_root.is_dir()
        extracted_safety = validate_tree_safety(extracted_root)
        assert (extracted_root / "AppRun").is_file()
        assert (extracted_root / f"{DESKTOP_ID}.desktop").is_file()
        assert (extracted_root / f"{DESKTOP_ID}.png").is_file()
        verify_staged_dir(inspector, record, extracted_root / APP_SUBDIR, stage)

        # Confirm digest unchanged after round-trip verification and publish cleanly
        assert sha256_file(built_image) == image_sha
        stage_out = work / "out"
        stage_out.mkdir(mode=0o700)
        final_image = stage_out / filename
        os.replace(built_image, final_image)
        shutil.copyfile(record, stage_out / "stage.json")
        os.chmod(stage_out / "stage.json", 0o644)
        receipt = {
            "schema": "variant1.linux-appimage.v1",
            "platform": "linux-x86_64",
            "version": version,
            "file": filename,
            "bytes": image_bytes,
            "sha256": image_sha,
            "compression": compression,
            "desktop_id": DESKTOP_ID,
            "app_subdir": APP_SUBDIR.as_posix(),
            "tree_sha256": tree_sha256,
            "host_sha256": host_sha256,
            "desktop_sha256": stage["desktop_sha256"],
            "worker_sha256": stage["worker_sha256"],
            "worker_contract_sha256": stage["worker_contract_sha256"],
            "managed_browser_sha256": stage.get("managed_browser_sha256"),
            "desktop_driver_sha256": stage.get("desktop_driver_sha256"),
            "stage_sha256": sha256_file(stage_out / "stage.json"),
            "appimagetool_sha256": sha256_file(appimagetool),
            "runtime_file_sha256": sha256_file(runtime_file) if runtime_file else None,
            "appdir_safety": safety,
            "extracted_safety": extracted_safety,
            "extract_verified": True,
        }
        (stage_out / "appimage.json").write_text(
            json.dumps(receipt, indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )
        os.chmod(stage_out / "appimage.json", 0o644)
        os.chmod(stage_out, 0o755)
        shutil.move(str(stage_out), str(out_dir))
    return receipt


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--staged-app", type=Path, required=True)
    parser.add_argument("--record", type=Path, required=True)
    parser.add_argument("--host", type=Path, required=True, help="external trusted variant1-host inspector")
    parser.add_argument("--host-sha256", required=True)
    parser.add_argument("--tree-sha256", required=True)
    parser.add_argument("--appimagetool", type=Path, required=True)
    parser.add_argument("--runtime-file", type=Path, help="Use a pinned local Type 2 runtime")
    parser.add_argument("--out-dir", type=Path, required=True)
    parser.add_argument("--checkout", type=Path, default=ROOT)
    parser.add_argument("--comp", default="zstd", choices=("zstd", "gzip", "xz"))
    args = parser.parse_args()
    receipt = build_appimage(
        args.staged_app,
        args.record,
        args.host,
        args.host_sha256,
        args.tree_sha256,
        args.appimagetool,
        args.out_dir,
        args.checkout,
        compression=args.comp,
        runtime_file=args.runtime_file,
    )
    print(json.dumps(receipt, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()

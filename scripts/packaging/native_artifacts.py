"""Name, check and collect native release assets without running the payload."""
from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import shutil

ROOT = Path(__file__).resolve().parents[2]
PACKAGE = json.loads((ROOT / "package.json").read_bytes())
VERSION = PACKAGE["version"]
MSI = PACKAGE["nativeMsiVersion"]
PLATFORMS = {
    "macos": ("macos", "aarch64"),
    "windows": ("windows", "x86_64"),
    "linux": ("linux", "x86_64"),
}


def require(ok, message):
    if not ok:
        raise ValueError(message)


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def regular(path):
    return path.is_file() and not path.is_symlink() and not path.is_junction()


def write(path, obj):
    with path.open("x", encoding="utf-8", newline="\n") as file:
        json.dump(obj, file, indent=2, sort_keys=True)
        file.write("\n")


def manifest_name(os_name):
    return f"native-{os_name}.json"


def msi_identity(version=MSI):
    return runpy.run_path(str(ROOT / "packaging/windows/build-native-windows.py"))["identity"](version, "")


def asset_names(os_name, stage):
    platform, arch = PLATFORMS[os_name]
    require(re.fullmatch(r"[0-9a-zA-Z][0-9a-zA-Z.+-]*", VERSION), "Invalid application version")
    require(stage["schema"] == "variant1.installation-stage.v1"
            and stage["status"] == "staged" and stage["desktop_verified"] is True
            and (stage["platform"], stage["arch"], stage["version"]) == (platform, arch, VERSION),
            "Wrong stage, platform or application version")
    for key in ("tree", "host", "desktop", "worker", "runtime", "worker_contract"):
        require(re.fullmatch(r"[0-9a-f]{64}", stage[f"{key}_sha256"]), f"Invalid {key} digest")
    stem = f"VARIANT-1-native-{VERSION}"
    short = stage["tree_sha256"][:16]
    packages = {
        "macos": f"{stem}-macos-aarch64-{short}.zip",
        "linux": f"{stem}-x86_64-{short}.AppImage",
        "windows": f"{stem}-windows-x64-{MSI}.msi",
    }
    return {
        "installer": packages[os_name],
        "stage": f"{os_name}-stage.json",
        "receipt": f"{os_name}-package.json",
        "inspector": f"{os_name}-verifier" + (".exe" if os_name == "windows" else ""),
        **({"helper": "install-linux-native.py"} if os_name == "linux" else {}),
    }


def describe(folder, names):
    assets = {}
    for key, name in names.items():
        path = folder / name
        require(regular(path) and path.stat().st_size > 0, f"Missing or redirected {name}")
        assets[key] = {"name": name, "bytes": path.stat().st_size, "sha256": digest(path)}
    return assets


def verify_receipt(folder, platform, names, stage, assets):
    proof = json.loads((folder / names["receipt"]).read_bytes())
    package = assets["installer"]
    require(assets["inspector"]["sha256"] == stage["host_sha256"], "Verifier mismatch")
    if platform == "windows":
        require(proof["schema"] == "variant1.windows-msi.v1" and not proof["test_id"]
                and proof["identity"] == msi_identity() and proof["stage"] == stage
                and proof["record_sha256"] == assets["stage"]["sha256"]
                and (proof["msi_bytes"], proof["msi_sha256"]) == (package["bytes"], package["sha256"]),
                "Wrong MSI family, version or payload")
        return
    require(all(package[k] == proof["file" if k == "name" else k] for k in package)
            and proof["stage_sha256"] == assets["stage"]["sha256"]
            and all(proof[k] == stage[k] for k in ("version", "tree_sha256", "host_sha256")),
            "Package differs from its build receipt")
    if platform == "macos":
        require(proof["schema"] == "variant1.macos-archive.v1" and proof["arch"] == stage["arch"],
                "Unexpected Mac archive")
    else:
        require(proof["schema"] == "variant1.linux-appimage.v1" and proof["extract_verified"] is True
                and assets["helper"]["sha256"] == digest(ROOT / "packaging/linux/install-linux-native.py"),
                "Unexpected Linux payload or installer")


def inspect(folder, platform, revision, *, full=True, pin=None):
    path = folder / manifest_name(platform)
    require(regular(path) and (pin is None or digest(path) == pin), "Invalid manifest or pin")
    manifest = json.loads(path.read_bytes())
    require(manifest["schema"] == "variant1.native-release.v1" and manifest["version"] == VERSION
            and manifest["platform"] == platform and manifest["revision"] == revision,
            "Incorrect release revision or platform")
    record = folder / f"{platform}-stage.json"
    require(regular(record), "Missing stage record")
    stage = json.loads(record.read_bytes())
    if full:
        for key in ("desktop_driver_sha256", "managed_browser_sha256"):
            require(re.fullmatch("[a-f0-9]{64}", stage.get(key, "")), f"Missing {key}")
    names = asset_names(platform, stage)
    require({p.name for p in folder.iterdir()} == {*names.values(), path.name}, "Unexpected release assets")
    assets = describe(folder, names)
    require(assets == manifest["assets"], "Changed release assets")
    verify_receipt(folder, platform, names, stage, assets)
    return stage, {key: folder / name for key, name in names.items()}


def collect(input_dir, out, revision):
    require(re.fullmatch("[0-9a-f]{40}", revision), "Missing source revision")
    out.mkdir()
    checksums = []
    worker_contracts = set()
    for name in PLATFORMS:
        folder = input_dir / f"native-{name}"
        stage, _ = inspect(folder, name, revision)
        worker_contracts.add(stage["worker_contract_sha256"])
        for source in sorted(folder.iterdir()):
            dest = out / source.name
            require(not os.path.lexists(dest), "Asset name collision")
            shutil.copyfile(source, dest)
            checksums.append(f"{digest(dest)}  {dest.name}\n")
    require(len(worker_contracts) == 1, "Cross-platform worker contract mismatch")
    (out / "SHA256SUMS").write_text("".join(checksums), encoding="ascii", newline="\n")

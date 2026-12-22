"""Platform packaging tools and extraction of locally built native artifacts."""
from pathlib import Path
import json
import os
import runpy
import shutil
import subprocess
import sys
import urllib.request
import xml.etree.ElementTree as ET
import zipfile

from native_artifacts import MSI, ROOT, digest, msi_identity, regular, require

TOOLS = {
    "wix314-binaries.zip": (
        "wixtoolset/wix3/releases/download/wix3141rtm",
        "6ac824e1642d6f7277d0ed7ea09411a508f6116ba6fae0aa5f2c7daa2ff43d31",
    ),
    "appimagetool-x86_64.AppImage": (
        "AppImage/appimagetool/releases/download/continuous",
        "e8c1169c4af66c3184d7ee110713d4be04befe671fa358e2c1591ee840553b03",
    ),
    "runtime-x86_64": (
        "AppImage/type2-runtime/releases/download/continuous",
        "617aa77314d57c8b8e4fae9c3f0b35af7b30d5529cb69e98f64f92510ed98a46",
    ),
}


def tool(work, name):
    repo, expected = TOOLS[name]
    path = work / name
    if tools := os.environ.get("VARIANT1_PACKAGE_TOOLS"):
        shutil.copyfile(Path(tools).resolve(strict=True) / name, path)
    else:
        with urllib.request.urlopen(f"https://github.com/{repo}/{name}", timeout=90) as source:
            with path.open("xb") as target:
                shutil.copyfileobj(source, target)
    require(digest(path) == expected, f"Unexpected build tool hash for {name}")
    path.chmod(0o700)
    return path


def wix(work):
    directory = work / "wix"
    if not directory.exists():
        with zipfile.ZipFile(tool(work, "wix314-binaries.zip")) as archive:
            archive.extractall(directory)
    return directory


def run(args, *, cwd=ROOT, env=None, capture=False):
    return subprocess.run(args, cwd=cwd, env=env, check=True, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE if capture else None).stdout


def package(work, os_name, app, stage, paths):
    helper = [sys.executable, "-IB"]
    verify = ["--record", paths["stage"], "--host", paths["inspector"],
              "--host-sha256", stage["host_sha256"], "--tree-sha256", stage["tree_sha256"]]
    if os_name == "macos":
        original = app.parent / paths["installer"].name
        shutil.copyfile(original, paths["installer"])
        shutil.copyfile(app.parent / "archive.json", paths["receipt"])
    elif os_name == "windows":
        run([*helper, "scripts/build-native-windows.py", "--app", app, *verify,
             "--msi-version", MSI, "--wix", wix(work), "--out", paths["installer"]])
        paths["installer"].with_suffix(".msi.json").rename(paths["receipt"])
    else:
        dest = work / "image"
        run([*helper, "scripts/package-linux-appimage.py", "--staged-app", app, *verify,
             "--appimagetool", tool(work, "appimagetool-x86_64.AppImage"),
             "--runtime-file", tool(work, "runtime-x86_64"), "--out-dir", dest])
        shutil.copy2(dest / paths["installer"].name, paths["installer"])
        shutil.copyfile(dest / "appimage.json", paths["receipt"])
        shutil.copyfile(ROOT / "scripts/install-linux-native.py", paths["helper"])


def copy_msi_payload(product, extracted, dest):
    ns = {"w": "http://schemas.microsoft.com/wix/2006/wi"}
    source = product.find(".//w:Directory[@Id='NativeApp']", ns)
    require(source is not None and source.get("Name") == "app", "MSI application directory missing")
    payload = extracted / "File"

    def component(name):
        require(name and name not in (".", "..") and not any(c in name for c in "/\\:"),
                "Invalid MSI member name")
        return name

    def visit(node, directory):
        directory.mkdir()
        for entry in node.findall("w:Directory", ns):
            visit(entry, directory / component(entry.get("Name")))
        for entry in node.findall("w:Component/w:File", ns):
            path = payload / component(entry.get("Id"))
            name = directory / component(entry.get("Name"))
            require(regular(path) and not os.path.lexists(name), "Missing or duplicate MSI member")
            shutil.copyfile(path, name)

    visit(source, dest)


def extract_msi(work, paths, dest):
    payload = work / "dark"
    doc = work / "extracted.wxs"
    run([wix(work) / "dark.exe", "-nologo", "-x", payload, paths["installer"], "-o", doc], cwd=work)
    ns = "{http://schemas.microsoft.com/wix/2006/wi}"
    product = ET.parse(doc).getroot().find(ns + "Product")
    identity = msi_identity()
    require(product is not None and product.get("Version") == MSI
            and product.get("Id", "").strip("{}").upper() == identity["ProductCode"]
            and product.get("UpgradeCode", "").strip("{}").upper() == identity["Family"],
            "MSI identity mismatch")
    require(digest(payload / "File/StageRecord") == digest(paths["stage"]), "MSI stage record mismatch")
    copy_msi_payload(product, payload, dest)


def check_linux_install(work, paths, inspector):
    home = work / "test-home"
    home.mkdir(mode=0o700)
    env = {"HOME": str(home), "PATH": "/usr/bin:/bin", "TMPDIR": str(work),
           "XDG_DATA_HOME": str(home / "share"), "XDG_CACHE_HOME": str(home / "cache")}

    def command(action, *args):
        return json.loads(run([sys.executable, "-IB", paths["helper"], action,
                               "--prefix", home / "install", "--bin-dir", home / "bin",
                               "--xdg-data-home", home / "share", *args],
                              env=env, cwd=home, capture=True))

    sha = digest(paths["installer"])
    command("install", "--appimage", paths["installer"], "--sha256", sha,
            "--record", paths["stage"], "--host", inspector)
    status = command("status")
    markers = ("installed", "launcher_present", "desktop_file_present")
    require(all(status[key] for key in markers) and status["live_sha256"] == sha,
            "Linux installer did not activate the verified image")
    command("uninstall")
    removed = command("status")
    require(not any(removed[key] for key in markers), "Linux installer left an active copy")


def qualify(work, os_name, stage, paths):
    inspector = work / ("verify.exe" if os_name == "windows" else "verify")
    shutil.copyfile(paths["inspector"], inspector)
    inspector.chmod(0o700)
    require(digest(inspector) == stage["host_sha256"], "Unexpected external inspector")
    if os_name == "macos":
        run(["/usr/bin/ditto", "-x", "-k", paths["installer"], work / "expanded"])
        app = work / "expanded/VARIANT-1 Native.app"
        root = app / "Contents/Resources"
        if "desktop_driver_sha256" in stage:
            driver = root / "bin/cua-driver/CuaDriver.app"
            run(["/usr/bin/codesign", "--verify", "--deep", "--strict", driver])
            run(["node", "-e", "require('./scripts/install-cua-driver').verifyMacApp(process.argv[1])", driver])
    elif os_name == "windows":
        root = app = work / "app"
        extract_msi(work, paths, app)
    else:
        image = work / "candidate.AppImage"
        shutil.copyfile(paths["installer"], image)
        image.chmod(0o700)
        run([image, "--appimage-extract"], cwd=work, capture=True)
        root = app = work / "squashfs-root/usr/lib/variant1"
        require(os.access(work / "squashfs-root/AppRun", os.X_OK), "AppRun missing")

    def verify():
        report = run([inspector, "--verify-installation", app, "--record", paths["stage"]],
                     cwd=work, capture=True)
        require(json.loads(report) == dict(stage, schema="variant1.installation-verification.v1", status="ok"),
                "Extraction does not match the original native installation")

    verify()
    backend = ROOT / "backend"
    bundle = runpy.run_path(str(backend / "worker_bundle.py"))
    require(bundle["source_identity"](backend)["contract_sha256"] == stage["worker_contract_sha256"],
            "The installed worker was built from different sources")
    worker = root / "bin" / ("variant1-worker.exe" if os_name == "windows" else "variant1-worker")
    bundle["_probe"](worker, bundle["_versions"](backend))
    verify()
    if os_name == "linux":
        check_linux_install(work, paths, inspector)

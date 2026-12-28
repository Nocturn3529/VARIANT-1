"""Build or independently qualify a native release on the target system."""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import platform
import re
import shutil
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from native_artifacts import (PLATFORMS, ROOT, VERSION, asset_names, collect, describe, digest,
                              inspect, manifest_name, require, write)
from native_msi_history import check_history
from native_packaging import package, qualify, run


def system():
    name = {"darwin": "macos", "win32": "windows", "linux": "linux"}.get(sys.platform)
    machine = platform.machine().lower()
    arch = {"arm64": "aarch64", "amd64": "x86_64"}.get(machine, machine)
    require(name in PLATFORMS and PLATFORMS[name][1] == arch and sys.maxsize > 2**32,
            "Choose macOS arm64, Windows x64 or Linux x64 on a native runner")
    return name


def freeze(work, windows):
    worker_dir = ROOT / "worker"
    venv = work / "worker-env"
    run([sys.executable, "-I", "-m", "venv", venv])
    python = venv / ("Scripts/python.exe" if windows else "bin/python")
    run([python, "-I", "-m", "pip", "install", "--only-binary=:all:",
         "-r", "requirements-build.lock", "-r", "requirements-worker-build.lock"], cwd=worker_dir)
    run([python, "-I", "-m", "pip", "check"], cwd=worker_dir)
    run([python, "-IB", "-m", "PyInstaller", "--clean", "--workpath", work / "build",
         "--distpath", work / "frozen", "variant1_worker.spec"], cwd=worker_dir,
        env=dict(os.environ, PYINSTALLER_CONFIG_DIR=str(work / "cache")))
    return work / "frozen/bin" / ("variant1-worker.exe" if windows else "variant1-worker")


def build(work, name, out, revision, full):
    worker = freeze(work, name == "windows")
    mac = name == "macos"
    target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")).resolve()
    dest = work / "package"
    options = ["--managed-browser", "--desktop-driver"] if full else []
    result = run(["cargo", "native", "--archive-macos" if mac else "--stage", dest,
                  "--worker", worker, *options],
                 env=dict(os.environ, CARGO_TARGET_DIR=str(target)), capture=True)
    app = dest / "VARIANT-1 Native.app" if mac else dest
    record = (dest / "stage.json").read_bytes() if mac else result
    stage = json.loads(record)
    names = asset_names(name, stage)
    paths = {k: out / n for k, n in names.items()}
    paths["stage"].write_bytes(record)
    host = "variant1-host.exe" if name == "windows" else "variant1-host"
    shutil.copyfile(target / "release" / host, paths["inspector"])
    paths["inspector"].chmod(0o700)
    require(digest(paths["inspector"]) == stage["host_sha256"], "Host changed while packaging")
    package(work, name, app, stage, paths)
    write(out / manifest_name(name), dict(schema="variant1.native-release.v1", revision=revision,
                                         version=VERSION, platform=name, assets=describe(out, names)))
    inspect(out, name, revision, full=full)


def revision_check(revision):
    require(re.fullmatch("[0-9a-f]{40}", revision), "Expected the full Git commit ID")
    head = run(["git", "rev-parse", "HEAD"], capture=True).decode().strip()
    require(head == revision, "Unexpected checkout revision")
    require(not run(["git", "status", "--porcelain", "--untracked-files=no"], capture=True),
            "Tracked sources changed during packaging")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    cmds = parser.add_subparsers(dest="command", required=True)
    create = cmds.add_parser("build")
    create.add_argument("--out", type=Path)
    check = cmds.add_parser("qualify")
    check.add_argument("--manifest-sha256", required=True, help="Trusted SHA-256 from the build job")
    gather = cmds.add_parser("collect")
    gather.add_argument("--out", type=Path, required=True)
    history = cmds.add_parser("check-msi", help="Check upgrade order against published native releases")
    history.add_argument("--repository", required=True, help="GitHub owner/repository")
    for command in (check, gather):
        command.add_argument("--input", type=Path, required=True)
    for command in (check, create):
        command.add_argument("--lean", action="store_true", help="Local only, omit browser and driver")
    for command in (create, check, gather):
        command.add_argument("--revision", required=command is gather,
                             help="Bind to this clean checkout. Omit for unversioned local checks.")
    args = parser.parse_args()
    require(sys.version_info[:3] == (3, 13, 15), "Use CPython 3.13.15")
    if args.command == "check-msi":
        check_history(args.repository)
        return
    if args.revision is not None:
        revision_check(args.revision)
    if args.command == "collect":
        require(os.environ.get("GITHUB_REF") == f"refs/tags/v{VERSION}", "Tag does not match package.json")
        collect(args.input, args.out, args.revision)
        return
    name = system()
    with tempfile.TemporaryDirectory(prefix="v1dist-") as tmp:
        work = Path(tmp).resolve()
        if args.command == "qualify":
            stage, paths = inspect(args.input.resolve(strict=True), name, args.revision,
                                   full=not args.lean, pin=args.manifest_sha256)
            qualify(work, name, stage, paths)
            print(f"Verified {name} {VERSION} installation {stage['tree_sha256']}")
            return
        out = (args.out or ROOT / "dist/native" / name).absolute()
        require(not os.path.lexists(out), "Choose a new output directory with --out")
        out.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="native-", dir=out.parent) as staging:
            source = Path(staging).resolve()
            build(work, name, source, args.revision, not args.lean)
            if args.revision is not None:
                revision_check(args.revision)
            out.mkdir()
            for file in source.iterdir():
                file.rename(out / file.name)
        pin = digest(out / manifest_name(name))
        print(f"{name} manifest SHA-256 {pin}")
        if os.environ.get("GITHUB_OUTPUT"):
            with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
                print(f"manifest={pin}", file=output)


if __name__ == "__main__":
    main()

"""Exercise manual replacement of verified native Windows folders in a disposable directory."""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import zipfile


ROOT = Path(__file__).resolve().parents[1]
DESKTOP = Path("variant1-desktop.exe")
HOST = Path("bin/variant1-host.exe")
WORKER = Path("bin/variant1-worker.exe")


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


@dataclass(frozen=True)
class Package:
    app: Path
    inspector: Path
    record: Path
    stage: dict

    @classmethod
    def load(cls, options, side):
        app, inspector, record, host_hash, tree_hash = (
            getattr(options, f"{side}_{key}")
            for key in ("app", "host", "record", "host_sha256", "tree_sha256")
        )
        for path in (app, inspector, record):
            assert path.is_absolute() and path.resolve(strict=True) == path
        assert app.is_dir() and inspector.is_file() and record.is_file()
        assert not inspector.is_relative_to(app) and not record.is_relative_to(app)
        assert record.stat().st_size <= 16384 and digest(inspector) == host_hash
        stage = json.loads(record.read_bytes())
        assert stage["schema"] == "variant1.installation-stage.v1" and stage["status"] == "staged"
        assert stage["platform"] == "windows" and stage["arch"] == "x86_64"
        assert stage["desktop_verified"] is True
        assert stage["host_sha256"] == host_hash and stage["tree_sha256"] == tree_hash
        return cls(app, inspector, record, stage)

    def check(self, app: Path, *, blocked=False):
        assert digest(self.inspector) == self.stage["host_sha256"]
        assert json.loads(self.record.read_bytes()) == self.stage
        result = subprocess.run(
            [self.inspector, "--verify-installation", app, "--record", self.record],
            stdin=subprocess.DEVNULL, capture_output=True, timeout=240,
        )
        assert result.returncode == int(blocked) and not result.stderr, (result.returncode, result.stderr[:240])
        report = json.loads(result.stdout)
        assert report["schema"] == "variant1.installation-verification.v1"
        if blocked:
            assert report["status"] == "blocked" and report["reason"]
            return report["reason"]
        assert report == {**self.stage, "schema": report["schema"], "status": "ok"}
        assert json.loads((app / "package.json").read_bytes()) == {"version": report["version"]}
        for file, name in ((DESKTOP, "desktop"), (HOST, "host"), (WORKER, "worker")):
            assert digest(app / file) == report[f"{name}_sha256"]
        return report["tree_sha256"]


def make_archive(package: Package, path: Path) -> str:
    with zipfile.ZipFile(path, "x", compression=zipfile.ZIP_DEFLATED, compresslevel=1) as archive:
        for item in sorted(package.app.rglob("*")):
            assert not item.is_symlink() and not item.is_junction()
            archive.write(item, item.relative_to(package.app).as_posix())
    return digest(path)


def unpack(archive: Path, checksum: str, destination: Path, package: Package):
    if digest(archive) != checksum:
        raise ValueError("Archive digest mismatch")
    destination.mkdir()
    with zipfile.ZipFile(archive) as source:
        source.extractall(destination)
    package.check(destination)
    assert all(not (destination / name).samefile(package.app / name) for name in (HOST, DESKTOP, WORKER))


def exercise(home: Path, old: Package, new: Package, handoff: bool):
    live = home / "VARIANT-1 Native"
    backup = home / "Previous Ω"
    ready = home / "Candidate 東京"
    returned = home / "After rollback"
    archive = home / "candidate.zip"
    checks = {}
    old.check(old.app)
    new.check(new.app)
    shutil.copytree(old.app, live)
    checks["previous_ready"] = old.check(live)
    checksum = make_archive(new, archive)
    incomplete = home / "truncated.zip"
    with archive.open("rb") as src:
        incomplete.write_bytes(src.read(4096))
    damaged = home / "damaged.zip"
    shutil.copyfile(archive, damaged)
    with damaged.open("r+b") as stream:
        stream.seek(archive.stat().st_size // 2)
        value = stream.read(1)
        stream.seek(-1, os.SEEK_CUR)
        stream.write(bytes([value[0] ^ 1]))
    for key, path, pin in (("truncated", incomplete, checksum), ("damaged", damaged, checksum),
                           ("wrong_digest", archive, digest(old.record))):
        try:
            unpack(path, pin, ready, new)
        except ValueError as exc:
            assert str(exc) == "Archive digest mismatch" and not ready.exists()
            checks[key] = "refused_before_extraction"
        else:
            raise AssertionError(f"Accepted invalid archive: {key}")
    partial = home / "Incomplete"
    partial.mkdir()
    shutil.copyfile(new.app / "package.json", partial / "package.json")
    checks["incomplete_tree"] = new.check(partial, blocked=True)
    unpack(archive, checksum, ready, new)
    checks["clean_install"] = new.check(ready)
    checks["wrong_record"] = old.check(ready, blocked=True)
    checks["cancel_before_replacement"] = old.check(live)
    try:
        ready.rename(live)
    except FileExistsError:
        checks["occupied_target"] = old.check(live)
    else:
        raise AssertionError("Replaced an occupied folder")

    # A separate process exits at the gap between the two manual directory moves.
    interrupted = subprocess.run(
        [sys.executable, "-I", "-c", "import os, sys; os.rename(sys.argv[1], sys.argv[2]); os._exit(23)",
         live, backup], timeout=20, cwd=home,
    )
    assert interrupted.returncode == 23 and not live.exists()
    old.check(backup)
    backup.rename(live)
    checks["interrupted_before_promotion"] = old.check(live)

    def promote():
        old.check(live)
        new.check(ready)
        live.rename(backup)
        try:
            ready.rename(live)
            checks["replacement"] = new.check(live)
            checks["prior_retained"] = old.check(backup)
        except BaseException:
            if not live.exists():
                backup.rename(live)
            raise

    def restore():
        old.check(backup)
        new.check(live)
        live.rename(returned)
        backup.rename(live)
        checks["rollback"] = old.check(live)
        checks["candidate_retained"] = new.check(returned)
        return new.inspector

    data = None
    if handoff:
        os.environ["VARIANT1_RUST_HOST"] = str(live / HOST)
        sys.path.insert(0, str(ROOT / "backend"))
        from tests.test_rust_host_release_handoff import rehearse

        working = home / "Handoff"
        working.mkdir()
        data = rehearse(working, live, previous_host=live / HOST, previous_package=live,
                        install_candidate=promote, restore_previous=restore)
    else:
        promote()
        restore()
    assert old.check(live) == old.check(old.app)
    assert new.check(returned) == new.check(new.app)
    assert digest(archive) == checksum
    return {"archive_sha256": checksum, "archive_bytes": archive.stat().st_size,
            "checks": checks, "data": data, "source_apps_unchanged": True}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for side in ("previous", "candidate"):
        for option in ("app", "host", "record", "host-sha256", "tree-sha256"):
            parser.add_argument(f"--{side}-{option}", required=True, type=str if option.endswith("sha256") else Path)
    parser.add_argument("--with-handoff", action="store_true")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if sys.platform != "win32" or platform.machine().lower() not in ("amd64", "x86_64"):
        parser.error("Run on Windows x64")
    if not sys.flags.isolated or not sys.dont_write_bytecode or not __debug__:
        parser.error("Run the checkout Python with -IB and assertions enabled")
    old, new = (Package.load(args, side) for side in ("previous", "candidate"))
    assert old.stage["tree_sha256"] != new.stage["tree_sha256"]
    assert old.stage["host_sha256"] != new.stage["host_sha256"]
    assert not old.app.is_relative_to(new.app) and not new.app.is_relative_to(old.app)
    assert args.out.is_absolute() and args.out.parent.resolve(strict=True) == args.out.parent
    assert not os.path.lexists(args.out)
    for app in (old.app, new.app):
        assert not any(item.is_relative_to(app) for item in (args.out, old.inspector, new.inspector, old.record, new.record))
    with tempfile.TemporaryDirectory(prefix="v1-install-") as directory:
        home = Path(directory).resolve(strict=True)
        assert not home.is_relative_to(ROOT) and not home.is_relative_to(old.app) and not home.is_relative_to(new.app)
        for key in tuple(os.environ):
            if key not in {"SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT", "PROCESSOR_ARCHITECTURE"}:
                del os.environ[key]
        os.environ.update(PATH=str(Path(os.environ["SYSTEMROOT"]) / "System32"),
                          PIP_NO_INDEX="1", NO_PROXY="127.0.0.1,localhost", VARIANT1_CUA_DRIVER="disabled")
        for key in ("APPDATA", "LOCALAPPDATA", "TEMP", "TMP", "USERPROFILE", "HOME"):
            os.environ[key] = directory
        tempfile.tempdir = directory
        result = exercise(home, old, new, args.with_handoff)
    assert not home.exists()
    report = {"schema": "variant1.windows-manual-install.v1", "platform": "windows-x86_64",
              "previous": old.stage, "candidate": new.stage, "format": "private-zip",
              "same_version": old.stage["version"] == new.stage["version"], "gui": False,
              "update_feed": False, "scratch_removed": True,
              "profile_inspector_sha256": new.stage["host_sha256"] if args.with_handoff else None, **result}
    raw = (json.dumps(report, indent=2, sort_keys=True) + "\n").encode()
    with args.out.open("xb") as stream:
        stream.write(raw)
    print(json.dumps({"report_sha256": hashlib.sha256(raw).hexdigest(), "checks": len(result["checks"])}))


if __name__ == "__main__":
    main()

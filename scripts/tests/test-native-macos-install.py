"""Rehearse an offline macOS ZIP install, manual replacement and return on disposable copies."""

import argparse
import ctypes
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import zipfile


ROOT = Path(__file__).resolve().parents[2]
RESOURCES = Path("Contents/Resources")
LAUNCHER = Path("Contents/MacOS/variant1-desktop")
HOST = RESOURCES / "bin/variant1-host"
WORKER = RESOURCES / "bin/variant1-worker"
NAME = "VARIANT-1 Native.app"
MIB = 1024 * 1024
RESERVE = 320 * MIB
RENAME_EXCL = 0x00000004


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def native(operation, source, destination):
    """Use only on fresh paths inside this process's private directory."""
    assert source.resolve(strict=True) == source and destination.parent.resolve(strict=True) == destination.parent
    function = getattr(ctypes.CDLL(None, use_errno=True), operation)
    function.argtypes = (ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint)
    function.restype = ctypes.c_int
    flags = RENAME_EXCL if operation == "renamex_np" else 0
    if function(os.fsencode(source), os.fsencode(destination), flags):
        error = ctypes.get_errno()
        raise OSError(error, operation + " " + os.strerror(error))


def move(source, destination):
    inode = source.stat().st_ino
    native("renamex_np", source, destination)
    assert not os.path.lexists(source) and destination.stat().st_ino == inode


def replace_app(live, retained, incoming):
    original = live.stat()
    move(live, retained)
    try:
        move(incoming, live)
    except BaseException:
        if not os.path.lexists(live) and os.path.samestat(original, retained.stat()):
            move(retained, live)
        raise


def interrupt(live, retained, active, waiting, incoming, snapshot):
    """Stop after the first exclusive move, verify both apps and restore the active one."""
    original, candidate = live.stat(), waiting.stat()
    pending = incoming.verify(waiting)
    before = snapshot() if snapshot else None
    child = subprocess.run(
        [sys.executable, "-IBS", "-c",
         "import os, runpy, sys\n"
         "from pathlib import Path\n"
         "move = runpy.run_path(sys.argv[1])['move']\n"
         "move(Path(sys.argv[2]), Path(sys.argv[3]))\n"
         "os._exit(23)",
         Path(__file__).resolve(), live, retained],
        stdin=subprocess.DEVNULL, capture_output=True, timeout=20,
    )
    assert child.returncode == 23 and not child.stderr, (child.returncode, child.stderr[:160])
    assert not os.path.lexists(live) and os.path.samestat(original, retained.stat())
    assert os.path.samestat(candidate, waiting.stat())
    active.verify(retained)
    assert incoming.verify(waiting) == pending
    if snapshot:
        assert snapshot() == before
    move(retained, live)
    assert os.path.samestat(original, live.stat()) and not os.path.lexists(retained)
    restored = active.verify(live)
    if snapshot:
        assert snapshot() == before
    return {"child_exit": child.returncode, "live_absent_after_interrupt": True,
            "restored": restored, "waiting": pending, "profiles_checked": len(before) if snapshot else 0}


def command(*args, code=0):
    result = subprocess.run(args, stdin=subprocess.DEVNULL, capture_output=True, timeout=240)
    assert result.returncode == code and not result.stderr, (Path(args[0]).name, result.returncode,
                                                              result.stderr[:160])
    return result.stdout


def checked_file(path):
    assert path.is_absolute() and path.resolve(strict=True) == path and path.is_file()
    return path


@dataclass(frozen=True)
class Package:
    app: Path
    inspector: Path
    record: Path
    stage: dict

    @classmethod
    def load(cls, options, prefix):
        app, inspector, record, host_hash, tree_hash = (
            getattr(options, prefix + "_" + field)
            for field in ("app", "host", "record", "host_sha256", "tree_sha256")
        )
        assert app.is_absolute() and app.resolve(strict=True) == app and app.is_dir() and app.suffix == ".app"
        assert all(re.fullmatch("[0-9a-f]{64}", value) for value in (host_hash, tree_hash))
        assert not inspector.is_relative_to(app) and not record.is_relative_to(app)
        assert digest(checked_file(inspector)) == host_hash and os.access(inspector, os.X_OK)
        assert checked_file(record).stat().st_size <= 16384
        stage = json.loads(record.read_bytes())
        assert stage["schema"] == "variant1.installation-stage.v1" and stage["status"] == "staged"
        assert stage["platform"] == "macos" and stage["arch"] == "aarch64" and stage["desktop_verified"] is True
        assert stage["host_sha256"] == host_hash and stage["tree_sha256"] == tree_hash
        return cls(app, inspector, record, stage)

    def verify(self, app, *, blocked=False):
        assert digest(self.inspector) == self.stage["host_sha256"]
        assert json.loads(self.record.read_bytes()) == self.stage
        response = json.loads(command(self.inspector, "--verify-installation", app, "--record", self.record,
                                      code=int(blocked)))
        assert response["schema"] == "variant1.installation-verification.v1"
        if blocked:
            assert response["status"] == "blocked" and response["reason"]
            return response["reason"]
        assert response == {**self.stage, "schema": "variant1.installation-verification.v1", "status": "ok"}
        plist = plistlib.loads((app / "Contents/Info.plist").read_bytes())
        assert plist["CFBundleIdentifier"] == "app.variant1.desktop.native"
        assert plist["CFBundleExecutable"] == LAUNCHER.name and plist["CFBundlePackageType"] == "APPL"
        version = self.stage["version"]
        assert plist["CFBundleVersion"] == plist["CFBundleShortVersionString"] == version.split("-")[0]
        assert json.loads((app / RESOURCES / "package.json").read_bytes()) == {"version": version}
        for name, field in ((HOST, "host"), (WORKER, "worker"), (LAUNCHER, "desktop")):
            path = checked_file(app / name)
            assert os.access(path, os.X_OK) and digest(path) == self.stage[field + "_sha256"]
        assert not any((app / RESOURCES / name).exists() for name in ("backend", "worker", "app.asar"))
        return self.stage["tree_sha256"]


def archive_info(path):
    return {"bytes": checked_file(path).stat().st_size, "sha256": digest(path)}


def candidate_archive(archive, app, supplied, checksum):
    if supplied is None:
        assert checksum is None
        command("/usr/bin/ditto", "-c", "-k", "--norsrc", "--keepParent", app, archive)
        return archive_info(archive)
    pin = archive_info(supplied)
    if pin["sha256"] != checksum:
        raise ValueError("archive_mismatch")
    with supplied.open("rb") as source, archive.open("xb") as output:
        shutil.copyfileobj(source, output, length=MIB)
    assert not archive.samefile(supplied)
    if archive_info(archive) != pin:
        raise ValueError("archive_mismatch")
    return pin


def prepare(archive, pin, destination, package):
    """Only accept this run's pinned archive. Extract into a new, empty directory."""
    if archive_info(archive) != pin:
        raise ValueError("archive_mismatch")
    checks = {str(p.relative_to(package.app.parent)): p for p in package.app.rglob("*")}
    checks[package.app.name] = package.app
    members = set()
    expanded = 0
    with zipfile.ZipFile(archive) as source:
        for item in source.infolist():
            name = item.filename.removesuffix("/")
            assert item.orig_filename == item.filename and name in checks and name not in members
            members.add(name)
            origin = checks[name]
            info = origin.lstat()
            mode = item.external_attr >> 16
            if stat.S_ISLNK(info.st_mode):
                assert origin.resolve(strict=True).is_relative_to(package.app)
                target = os.fsencode(os.readlink(origin))
                assert not item.is_dir() and stat.S_ISLNK(mode) and item.file_size == len(target)
                assert source.read(item) == target
            elif stat.S_ISREG(info.st_mode):
                assert not item.is_dir() and stat.S_ISREG(mode) and not mode & 0o6000
                assert item.file_size == info.st_size
                expanded += item.file_size
            else:
                assert stat.S_ISDIR(info.st_mode) and item.is_dir() and stat.S_ISDIR(mode)
    assert all(name in members or stat.S_ISDIR(p.lstat().st_mode) for name, p in checks.items())
    if shutil.disk_usage(destination.parent).free < expanded + RESERVE:
        raise RuntimeError("insufficient room for clean extraction and reserve")
    destination.mkdir(mode=0o700)
    command("/usr/bin/ditto", "-x", "-k", archive, destination)
    unpacked, = destination.iterdir()
    assert unpacked.name == package.app.name and unpacked.resolve(strict=True) == unpacked
    package.verify(unpacked)
    for origin in (HOST, WORKER, LAUNCHER):
        assert not (unpacked / origin).samefile(package.app / origin)
    for path in checks.values():
        if stat.S_ISREG(path.lstat().st_mode):
            peer = unpacked / path.relative_to(package.app)
            assert (path.stat().st_mode & 0o111 != 0) == (peer.stat().st_mode & 0o111 != 0)
            assert not peer.stat().st_mode & 0o6000
    assert archive_info(archive) == pin
    return unpacked, {"expanded_bytes": expanded, "entries": len(members)}


def expect_rejection(path, pin, destination, package):
    try:
        prepare(path, pin, destination, package)
    except ValueError as exc:
        assert str(exc) == "archive_mismatch" and not os.path.lexists(destination)
        return "refused_before_extraction"
    raise AssertionError("bad archive accepted")


def plan_install(archive, pin, destination, package, proceed):
    """Model the two review points of a manual install. No feed or in-app updater."""
    if not proceed("before_prepare"):
        return None
    unpacked, details = prepare(archive, pin, destination, package)
    if not proceed("after_prepare"):
        return None
    return unpacked, details


def profile_check(host, source, *args):
    report = json.loads(command(host, "--check-profile", source, *args, "--verify-upgrade", "--verify-artifacts"))
    assert report["schema"] == "variant1.profile-check.v1" and report["status"] in ("ok", "review")
    assert report["host_locks_verified"]
    return report


def backup(host, source, destination):
    result = json.loads(command(host, "--copy-profile", source, destination))
    assert result["schema"] == "variant1.profile-copy.v1" and result["created"]
    check = profile_check(host, source, "--verify-copy", destination)
    assert result["verified_copy"] == check["verified_copy"]
    assert check["artifact_integrity"]["objects"] >= 1
    return result["verified_copy"]


def exercise_saved_data(home, live, upgrade, rollback):
    """Start the active package at one path. Each switch happens with both hosts stopped."""
    os.environ["VARIANT1_RUST_HOST"] = str(live / HOST)
    sys.path.insert(0, str(ROOT / "worker"))
    from tests.packaging import test_release_handoff as fixture

    root, binary = live / RESOURCES, live / HOST
    original, trial, saved = home / "Original Ω", home / "Trial 東京", home / "Before return"
    effect, returned = home / "trial-effect", home / "return-effect"
    original.mkdir()
    with fixture.loopback_provider(home) as provider:
        shutil.copytree(home / "config", original / "config")
        prompts = ["Before replacement Ω"]
        with fixture.previous_chat(original, binary, root) as (ws, session):
            sid = session["id"]
            fixture.check_chat(session, sid, [])
            fixture.turn(ws, sid, "initial", prompts[0])
            original_catalog = fixture.catalog(ws)
        artifact = fixture.ContentAddressedArtifactStore(str(original / "data/astb/artifacts")).put_bytes(
            b"Mac installation fixture", scope="chat:" + sid, kind="attachment", media_type="text/plain")
        before = fixture.snapshot(original)
        assert len(provider.calls) == 1 and not (original / "backend.json").exists()
        upgrade(lambda: (fixture.snapshot(original),))
        first = backup(binary, original, trial)
        with fixture.trial_chat(trial, binary, root) as (ws, session):
            fixture.check_chat(session, sid, prompts)
            upgrade_review = fixture.review_focus_catalog(ws, sid, original_catalog)
            assert len(provider.calls) == 1
            provider.tool = fixture.cell(effect, sid, True)
            prompts.append("One trial cell")
            fixture.turn(ws, sid, "trial", prompts[-1])
            provider.tool = None
            worker = fixture.checked_worker(ws, provider, root)
        assert not worker.is_running() and effect.read_bytes() == b"x" and len(provider.calls) == 3
        with fixture.trial_chat(trial, binary, root) as (ws, session):
            fixture.check_chat(session, sid, prompts)
            rejected = fixture.reject_duplicates(ws, sid, "initial", "trial")
            trial_catalog = fixture.catalog(ws)
            assert not fixture.inventory(ws)
        after = profile_check(binary, original, "--verify-history", trial)
        assert after["verified_receipts"]["run_settlements"] == 1
        assert after["verified_receipts"]["budget_charges"] == 1
        second = backup(binary, trial, saved)
        saved_snapshot = fixture.snapshot(saved)
        assert not (trial / "backend.json").exists()
        rollback(lambda: tuple(fixture.snapshot(path) for path in (original, trial, saved)))
        # Return on the newer working copy only after the earlier host checks it offline.
        profile_check(binary, saved, "--verify-copy", trial)
        with fixture.previous_chat(trial, binary, root) as (ws, session):
            fixture.check_chat(session, sid, prompts)
            return_review = fixture.review_focus_catalog(ws, sid, trial_catalog, returning=True)
            assert bool(upgrade_review) == bool(return_review)
            rejected += fixture.reject_duplicates(ws, sid, "initial", "trial")
            assert len(provider.calls) == 3
            provider.tool = fixture.cell(returned, sid, True)
            prompts.append("One cell after return")
            fixture.turn(ws, sid, "rollback", prompts[-1])
            provider.tool = None
            earlier_worker = fixture.checked_worker(ws, provider, root)
        assert not earlier_worker.is_running() and returned.read_bytes() == b"x"
        with fixture.previous_chat(trial, binary, root) as (ws, session):
            fixture.check_chat(session, sid, prompts)
            rejected += fixture.reject_duplicates(ws, sid, "rollback")
        final = profile_check(binary, original, "--verify-history", trial)
        retained = profile_check(binary, saved, "--verify-history", trial)
        for item in (after, final, retained):
            assert item["verified_history"]["extended_branches"] == 1
            assert item["verified_artifacts"]["status"] == "retained"
            assert item["verified_artifacts"]["retained"]["grants"] >= 1
            assert item["trial_profile"]["artifact_integrity"]["bytes"] >= artifact.bytes
        assert final["verified_receipts"] == after["verified_receipts"]
        assert retained["verified_receipts"] == {"run_settlements": 2, "budget_events": 2,
                                                "budget_charges": 2, "tool_admissions": 1, "tool_outcomes": 1}
        assert before == fixture.snapshot(original) and saved_snapshot == fixture.snapshot(saved)
        assert len(provider.calls) == 5 and len(session["messages"]) == 6 and rejected == 5
        assert effect.read_bytes() == returned.read_bytes() == b"x" and not (trial / "backend.json").exists()
        return {"turns": len(prompts), "messages": len(session["messages"]), "loopback_requests": len(provider.calls),
                **({"catalog_reviews": [upgrade_review, return_review]} if upgrade_review else {}),
                "trial_effects": effect.stat().st_size, "return_effects": returned.stat().st_size,
                "rejected_duplicates": rejected, "receipts": retained["verified_receipts"],
                "retained_artifacts": retained["verified_artifacts"]["retained"],
                "original_unchanged": True, "backup_unchanged": True, "copies": [first, second]}


def exercise(home, old, new, handoff, supplied=None, checksum=None):
    paths = ("Applications", "Previous Ω", "Candidate 東京", "Clean install", "Failed copy", "Returned")
    for name in paths:
        (home / name).mkdir()
    live, prior, ready = (home / name / NAME for name in paths[:3])
    old.verify(old.app)
    new.verify(new.app)
    native("clonefile", old.app, live)
    assert not (live / HOST).samefile(old.app / HOST)
    original_inode = live.stat().st_ino

    def unchanged():
        assert live.stat().st_ino == original_inode
        return old.verify(live)

    unchanged()
    archive = home / "Candidate.zip"
    pin = candidate_archive(archive, new.app, supplied, checksum)
    result = {"archive": pin, "archive_source": "supplied" if supplied else "generated",
              "checks": {}, "interruptions": {}}
    checks = result["checks"]
    assert not ready.exists() and not prior.exists()
    cancelled = home / "Cancelled"
    assert plan_install(archive, pin, cancelled, new, lambda phase: False) is None
    assert not os.path.lexists(cancelled)
    checks["cancel_before_prepare"] = unchanged()

    # Rejected files never reach ditto. The source archive stays intact.
    incomplete = home / "Incomplete.zip"
    with archive.open("rb") as source, incomplete.open("xb") as output:
        output.write(source.read(4096))
    changed = home / "Damaged.zip"
    native("clonefile", archive, changed)
    assert not archive.samefile(changed)
    with changed.open("r+b") as output:
        output.seek(pin["bytes"] // 2)
        value = output.read(1)[0]
        output.seek(-1, os.SEEK_CUR)
        output.write(bytes([value ^ 1]))
    assert changed.stat().st_size == pin["bytes"]
    for path in (incomplete, changed):
        checks[path.stem.lower()] = expect_rejection(path, pin, home / "Must stay absent", new)
        unchanged()
    assert archive_info(archive) == pin
    checks["mismatched_pin"] = expect_rejection(archive, {**pin, "sha256": digest(old.record)},
                                               home / "Must stay absent", new)
    # The cancelled copy is retained for inspection, then explicitly selected for the next step.
    decisions = []

    def cancel_after_prepare(phase):
        decisions.append(phase)
        return phase == "before_prepare"

    extraction = home / "Unpacked Ω"
    assert plan_install(archive, pin, extraction, new, cancel_after_prepare) is None
    assert decisions == ["before_prepare", "after_prepare"]
    checks["cancel_after_prepare"] = unchanged()
    unpacked, = extraction.iterdir()
    assert not prior.exists() and not ready.exists()
    new.verify(unpacked)
    with zipfile.ZipFile(archive) as z:
        result["contents"] = {"entries": len(z.infolist()),
                              "expanded_bytes": sum(item.file_size for item in z.infolist())}
    checks["wrong_record"] = old.verify(unpacked, blocked=True)
    partial = home / "Failed copy" / NAME
    (partial / "Contents").mkdir(parents=True)
    shutil.copyfile(unpacked / "Contents/Info.plist", partial / "Contents/Info.plist")
    checks["partial_app"] = new.verify(partial, blocked=True)
    unchanged()
    # Clean install into an empty test folder. Never merge two .app directories.
    clean = home / "Clean install" / NAME
    move(unpacked, clean)
    checks["clean_install"] = new.verify(clean)
    move(clean, ready)
    new_inode = ready.stat().st_ino
    assert not prior.exists()
    unchanged()
    try:
        move(ready, live)
    except FileExistsError:
        assert ready.stat().st_ino == new_inode
        checks["occupied_destination"] = unchanged()
    else:
        raise AssertionError("occupied installation replaced")

    def upgrade(snapshot=None):
        unchanged()
        event = interrupt(live, prior, old, ready, new, snapshot)
        result["interruptions"]["promotion"] = event
        checks["interrupted_before_promotion"] = event["restored"]
        replace_app(live, prior, ready)
        assert live.stat().st_ino == new_inode and prior.stat().st_ino == original_inode
        checks["replacement"] = new.verify(live)
        checks["previous_retained"] = old.verify(prior)

    def rollback(snapshot=None):
        new.verify(live)
        returned = home / "Returned" / NAME
        event = interrupt(live, returned, new, prior, old, snapshot)
        result["interruptions"]["rollback"] = event
        checks["interrupted_before_rollback"] = event["restored"]
        replace_app(live, returned, prior)
        checks["rollback"] = unchanged()
        checks["candidate_retained"] = new.verify(returned)
        assert returned.stat().st_ino == new_inode

    if handoff:
        result["data"] = exercise_saved_data(home, live, upgrade, rollback)
    else:
        upgrade()
        rollback()
    assert unchanged() == old.verify(old.app)
    assert new.verify(home / "Returned" / NAME) == new.verify(new.app)
    assert archive_info(archive) == pin
    if supplied is not None:
        assert archive_info(supplied) == pin
    result["source_apps_unchanged"] = True
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for side in ("previous", "candidate"):
        for key in ("app", "host", "record", "host-sha256", "tree-sha256"):
            parser.add_argument(f"--{side}-{key}", required=True, type=str if key.endswith("sha256") else Path)
    parser.add_argument("--candidate-zip", type=Path, help="use a private copy of this canonical absolute ZIP path")
    parser.add_argument("--candidate-zip-sha256", help="trusted lowercase SHA-256 of the supplied candidate ZIP")
    parser.add_argument("--out", type=Path, required=True, help="new JSON file outside both applications")
    parser.add_argument("--with-handoff", action="store_true", help="also run local hosts and workers on a test profile")
    options = parser.parse_args()
    supplied, checksum = options.candidate_zip, options.candidate_zip_sha256
    if (supplied is None) != (checksum is None):
        parser.error("--candidate-zip and --candidate-zip-sha256 must be supplied together")
    if checksum is not None and not re.fullmatch("[0-9a-f]{64}", checksum):
        parser.error("--candidate-zip-sha256 must be 64 lowercase hexadecimal digits")
    if (sys.platform != "darwin" or os.uname().machine != "arm64" or os.geteuid() == 0
            or not __debug__ or not sys.flags.isolated or not sys.dont_write_bytecode):
        parser.error("use the checkout Python with -IB as a normal user on Apple Silicon")
    previous, candidate = [Package.load(options, side) for side in ("previous", "candidate")]
    a, b = previous.app, candidate.app
    assert not (a.is_relative_to(b) or b.is_relative_to(a))
    if supplied is not None:
        checked_file(supplied)
        assert not any(supplied.is_relative_to(app) for app in (a, b))
    assert previous.stage["host_sha256"] != candidate.stage["host_sha256"]
    assert previous.stage["tree_sha256"] != candidate.stage["tree_sha256"]
    out = options.out
    assert out.is_absolute() and out.parent.resolve(strict=True) == out.parent and not os.path.lexists(out)
    for app in (a, b):
        assert not any(p.is_relative_to(app) for p in (out, previous.inspector, candidate.inspector,
                                                       previous.record, candidate.record))
    os.umask(0o077)
    initial = Path.cwd()
    with tempfile.TemporaryDirectory(prefix="variant1-macos-") as name:
        home = Path(name).resolve(strict=True)
        assert home.resolve(strict=True) == home and not home.is_relative_to(ROOT)
        assert not any(home.is_relative_to(app) for app in (a, b))
        for folder in ("Home", "Tmp"):
            (home / folder).mkdir()
        os.environ.clear()
        os.environ.update(PATH="/usr/bin:/bin:/usr/sbin:/sbin", LANG="en_US.UTF-8", LC_ALL="en_US.UTF-8",
                          NO_PROXY="127.0.0.1", no_proxy="127.0.0.1", PIP_NO_INDEX="1",
                          VARIANT1_CUA_DRIVER="disabled")
        for key in ("HOME", "USERPROFILE", "CFFIXED_USER_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME"):
            os.environ[key] = str(home / "Home")
        for key in ("TMP", "TEMP", "TMPDIR"):
            os.environ[key] = str(home / "Tmp")
        tempfile.tempdir = str(home / "Tmp")
        os.chdir(home)
        try:
            result = exercise(home, previous, candidate, options.with_handoff, supplied, checksum)
        finally:
            os.chdir(initial)
    assert not os.path.lexists(home)
    report = {"schema": "variant1.macos-manual-install.v1", "platform": "macos-aarch64",
              "previous": previous.stage, "candidate": candidate.stage, "format": "private-zip",
              "same_version": previous.stage["version"] == candidate.stage["version"],
              "gui": False, "update_feed": False, "scratch_removed": True, **result}
    data = (json.dumps(report, sort_keys=True, indent=2) + "\n").encode()
    with out.open("xb") as stream:
        stream.write(data)
    print(json.dumps({"report_sha256": hashlib.sha256(data).hexdigest(),
                      "archive_sha256": result["archive"]["sha256"]}))


if __name__ == "__main__":
    main()

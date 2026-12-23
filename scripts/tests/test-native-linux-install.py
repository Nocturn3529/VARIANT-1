"""Exercise manual replacement and rollback of verified native Linux folders in a disposable directory."""

from __future__ import annotations

import argparse
import ctypes
from dataclasses import dataclass
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import platform
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile


ROOT = Path(__file__).resolve().parents[2]
DESKTOP = Path("variant1-desktop")
HOST = Path("bin/variant1-host")
WORKER = Path("bin/variant1-worker")
MIB = 1024 * 1024
RESERVE = 320 * MIB

# Linux x86_64 renameat2 syscall constants (matches rust/workbench-files/src/lib.rs)
SYS_RENAMEAT2_X86_64 = 316
AT_FDCWD = -100
RENAME_NOREPLACE = 1

_LIBC = ctypes.CDLL(None, use_errno=True)
_SYSCALL = _LIBC.syscall
_SYSCALL.restype = ctypes.c_long


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def checked_regular_file(path: Path) -> Path:
    info = path.lstat()
    assert path.is_absolute() and stat.S_ISREG(info.st_mode), f"Expected regular file: {path}"
    assert path.resolve(strict=True) == path, f"Unexpected symlink component: {path}"
    assert info.st_nlink == 1, f"Unexpected hard link count ({info.st_nlink}): {path}"
    assert (info.st_mode & 0o6000) == 0, f"Unexpected setuid/setgid bit: {path}"
    return path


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


@dataclass(frozen=True)
class Package:
    app: Path
    inspector: Path
    record: Path
    stage: dict

    @classmethod
    def load(cls, options: argparse.Namespace, side: str) -> Package:
        app, inspector, record, host_hash, tree_hash = (
            getattr(options, f"{side}_{key}")
            for key in ("app", "host", "record", "host_sha256", "tree_sha256")
        )
        for path in (app, inspector, record):
            assert path.is_absolute() and path.resolve(strict=True) == path, f"Non-canonical path: {path}"
        assert app.is_dir(), f"Missing application directory: {app}"
        checked_regular_file(inspector)
        checked_regular_file(record)
        assert os.access(inspector, os.X_OK), f"Inspector is not executable: {inspector}"
        assert not inspector.is_relative_to(app) and not record.is_relative_to(app)
        assert all(re.fullmatch("[0-9a-f]{64}", value) for value in (host_hash, tree_hash))
        assert record.stat().st_size <= 16384 and digest(inspector) == host_hash
        stage = json.loads(record.read_bytes())
        assert stage["schema"] == "variant1.installation-stage.v1" and stage["status"] == "staged"
        assert stage["platform"] == "linux" and stage["arch"] == "x86_64"
        assert stage["desktop_verified"] is True
        assert stage["host_sha256"] == host_hash and stage["tree_sha256"] == tree_hash
        return cls(app, inspector, record, stage)

    def check(self, app: Path, *, blocked: bool = False) -> str:
        assert digest(self.inspector) == self.stage["host_sha256"]
        assert json.loads(self.record.read_bytes()) == self.stage
        result = subprocess.run(
            [str(self.inspector), "--verify-installation", str(app), "--record", str(self.record)],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            timeout=240,
        )
        assert result.returncode == int(blocked) and not result.stderr, (
            result.returncode,
            result.stderr[:240],
        )
        report = json.loads(result.stdout)
        assert report["schema"] == "variant1.installation-verification.v1"
        if blocked:
            assert report["status"] == "blocked" and report["reason"]
            return str(report["reason"])
        assert report == {**self.stage, "schema": report["schema"], "status": "ok"}
        assert json.loads((app / "package.json").read_bytes()) == {"version": report["version"]}
        assert not any((app / name).exists() for name in ("backend", "worker", "app.asar"))
        for rel, name in ((DESKTOP, "desktop"), (HOST, "host"), (WORKER, "worker")):
            exe = checked_regular_file(app / rel)
            assert os.access(exe, os.X_OK), f"Installed executable lacks +x: {exe}"
            assert digest(exe) == report[f"{name}_sha256"]
        return str(report["tree_sha256"])


def _validate_relative_symlink(link_target: str, link_rel_parent: Path, root: Path) -> None:
    assert link_target and not os.path.isabs(link_target) and "\\" not in link_target and ":" not in link_target
    depth = len(link_rel_parent.parts)
    for part in link_target.split("/"):
        if part == "..":
            depth -= 1
        elif part not in ("", "."):
            depth += 1
        assert depth >= 0, f"Symlink target escapes installation root: {link_target}"


def _run_interrupted_move(source: Path, destination: Path, cwd: Path) -> subprocess.CompletedProcess[bytes]:
    """Run renameat2(RENAME_NOREPLACE) in an isolated child and exit abruptly with code 23."""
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
        timeout=20,
        cwd=cwd,
    )


def make_archive(package: Package, archive_path: Path) -> tuple[str, dict[str, int]]:
    """Create a deterministic PAX .tar.gz preserving relative symlinks and executable permissions."""
    entries = 0
    expanded_bytes = 0
    root = package.app.resolve(strict=True)
    with (
        archive_path.open("xb") as raw_stream,
        gzip.GzipFile(filename="", mode="wb", compresslevel=1, fileobj=raw_stream, mtime=0) as gz_stream,
        tarfile.open(fileobj=gz_stream, mode="w|", format=tarfile.PAX_FORMAT) as archive,
    ):
        for item in sorted(root.rglob("*"), key=lambda p: p.relative_to(root).as_posix()):
            rel = item.relative_to(root).as_posix()
            info = item.lstat()
            assert (info.st_mode & 0o7000) == 0, f"Refusing setuid/setgid/sticky entry: {item}"
            tar_info = tarfile.TarInfo(name=rel)
            tar_info.uid = 0
            tar_info.gid = 0
            tar_info.uname = ""
            tar_info.gname = ""
            tar_info.mtime = 0
            if stat.S_ISDIR(info.st_mode):
                tar_info.type = tarfile.DIRTYPE
                tar_info.mode = 0o700
                archive.addfile(tar_info)
            elif stat.S_ISLNK(info.st_mode):
                target = os.readlink(item)
                _validate_relative_symlink(target, item.parent.relative_to(root), root)
                assert item.resolve(strict=True).is_relative_to(root), f"Symlink escapes package: {item}"
                tar_info.type = tarfile.SYMTYPE
                tar_info.linkname = target
                tar_info.mode = 0o777
                archive.addfile(tar_info)
            elif stat.S_ISREG(info.st_mode):
                assert info.st_nlink == 1, f"Refusing hard-linked package file: {item}"
                tar_info.type = tarfile.REGTYPE
                tar_info.size = info.st_size
                tar_info.mode = 0o700 if (info.st_mode & 0o111) else 0o600
                expanded_bytes += info.st_size
                with item.open("rb") as stream:
                    archive.addfile(tar_info, stream)
            else:
                raise AssertionError(f"Unsupported package entry type: {item}")
            entries += 1
    return digest(archive_path), {"entries": entries, "expanded_bytes": expanded_bytes}


def unpack(archive_path: Path, expected_sha256: str, destination: Path, package: Package) -> dict[str, int]:
    """Verify archive SHA-256 and every tar member before extracting into a fresh private directory."""
    if digest(archive_path) != expected_sha256:
        raise ValueError("Archive digest mismatch")
    assert not os.path.lexists(destination)

    seen: set[str] = set()
    expanded = 0
    symlinks_to_check: list[Path] = []

    with tarfile.open(archive_path, "r:gz") as source:
        members = source.getmembers()
        assert members, "Empty archive"
        for member in members:
            name = member.name.rstrip("/")
            assert name and not name.startswith("/") and "\\" not in name
            parts = name.split("/")
            assert all(part not in ("", ".", "..") for part in parts), f"Unsafe archive path: {member.name}"
            assert name not in seen, f"Duplicate archive member: {name}"
            seen.add(name)
            assert (member.mode & 0o7000) == 0, f"Privileged mode bits in archive: {name}"
            assert not member.islnk() and not member.isdev(), f"Unsupported tar member type: {name}"
            if member.issym():
                _validate_relative_symlink(member.linkname, Path(name).parent, destination)
            elif member.isfile():
                assert member.size >= 0
                expanded += member.size
            else:
                assert member.isdir(), f"Unexpected tar entry: {name}"

        if shutil.disk_usage(destination.parent).free < expanded + RESERVE:
            raise RuntimeError("Insufficient disk space for clean extraction and reserve")

        destination.mkdir(mode=0o700)
        dest_root = destination.resolve(strict=True)
        for member in members:
            name = member.name.rstrip("/")
            target_path = dest_root / name
            assert not os.path.lexists(target_path)
            if member.isdir():
                target_path.mkdir(mode=0o700)
            elif member.isfile():
                target_path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
                extracted = source.extractfile(member)
                assert extracted is not None
                fd = os.open(
                    target_path,
                    os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0),
                    0o700 if (member.mode & 0o111) else 0o600,
                )
                written = 0
                with io.FileIO(fd, "wb") as out_file, extracted:
                    while True:
                        chunk = extracted.read(256 * 1024)
                        if not chunk:
                            break
                        out_file.write(chunk)
                        written += len(chunk)
                    out_file.flush()
                    os.fsync(out_file.fileno())
                assert written == member.size
                assert (target_path.lstat().st_mode & 0o6000) == 0
            elif member.issym():
                target_path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
                os.symlink(member.linkname, target_path)
                symlinks_to_check.append(target_path)

    dest_root = destination.resolve(strict=True)
    for link_path in symlinks_to_check:
        assert link_path.resolve(strict=True).is_relative_to(dest_root), f"Extracted link escaped root: {link_path}"

    package.check(dest_root)
    for rel in (HOST, DESKTOP, WORKER):
        assert not (dest_root / rel).samefile(package.app / rel)
    assert digest(archive_path) == expected_sha256
    return {"entries": len(seen), "expanded_bytes": expanded}


def plan_install(archive: Path, checksum: str, destination: Path, package: Package, proceed) -> dict[str, int] | None:
    """Model the two operator review checkpoints of a manual Linux archive install."""
    if not proceed("before_prepare"):
        return None
    details = unpack(archive, checksum, destination, package)
    if not proceed("after_prepare"):
        return None
    return details


def exercise(home: Path, checkout: Path, old: Package, new: Package, handoff: bool) -> dict:
    live = home / "VARIANT-1 Native"
    backup = home / "Previous Ω"
    ready = home / "Candidate 東京"
    cancelled = home / "Cancelled"
    unpacked_cancel = home / "Unpacked cancel Ω"
    clean = home / "Clean install"
    returned = home / "After rollback"
    archive = home / "candidate.tar.gz"
    checks: dict[str, str] = {}

    old.check(old.app)
    new.check(new.app)
    shutil.copytree(old.app, live, symlinks=True)
    original_inode = live.lstat().st_ino

    def live_unchanged() -> str:
        assert live.lstat().st_ino == original_inode
        return old.check(live)

    checks["previous_ready"] = live_unchanged()
    checksum, contents = make_archive(new, archive)

    # 1. Operator cancels before extraction
    assert plan_install(archive, checksum, cancelled, new, lambda _phase: False) is None
    assert not os.path.lexists(cancelled)
    checks["cancel_before_prepare"] = live_unchanged()

    # 2. Tampered / truncated / wrong-pin archives refused before creating destination
    incomplete = home / "truncated.tar.gz"
    with archive.open("rb") as src, incomplete.open("xb") as dst:
        dst.write(src.read(min(4096, max(64, archive.stat().st_size // 2))))
    damaged = home / "damaged.tar.gz"
    shutil.copyfile(archive, damaged)
    with damaged.open("r+b") as stream:
        stream.seek(archive.stat().st_size // 2)
        byte = stream.read(1)
        stream.seek(-1, os.SEEK_CUR)
        stream.write(bytes([byte[0] ^ 1]))

    for key, candidate_archive, pin in (
        ("truncated", incomplete, checksum),
        ("damaged", damaged, checksum),
        ("wrong_digest", archive, digest(old.record)),
    ):
        must_stay_absent = home / f"absent-{key}"
        try:
            unpack(candidate_archive, pin, must_stay_absent, new)
        except ValueError as exc:
            assert str(exc) == "Archive digest mismatch" and not os.path.lexists(must_stay_absent)
            checks[key] = "refused_before_extraction"
            live_unchanged()
        else:
            raise AssertionError(f"Accepted invalid archive: {key}")

    # 3. Incomplete installation tree blocked by verifier
    partial = home / "Incomplete"
    partial.mkdir(mode=0o700)
    shutil.copyfile(new.app / "package.json", partial / "package.json")
    checks["incomplete_tree"] = new.check(partial, blocked=True)
    live_unchanged()

    # 4. Operator cancels after extraction review; unpacked tree verifies and is then promoted cleanly
    decisions: list[str] = []

    def cancel_after_prepare(phase: str) -> bool:
        decisions.append(phase)
        return phase == "before_prepare"

    assert plan_install(archive, checksum, unpacked_cancel, new, cancel_after_prepare) is None
    assert decisions == ["before_prepare", "after_prepare"]
    checks["cancel_before_replacement"] = live_unchanged()
    new.check(unpacked_cancel)

    # 5. Wrong staging record fails closed
    checks["wrong_record"] = old.check(unpacked_cancel, blocked=True)

    # 6. Clean install move & verification
    move_exclusive(unpacked_cancel, clean)
    checks["clean_install"] = new.check(clean)
    move_exclusive(clean, ready)
    candidate_inode = ready.lstat().st_ino
    assert not os.path.lexists(backup)
    live_unchanged()

    # 7. Occupied destination refused by renameat2(RENAME_NOREPLACE)
    try:
        move_exclusive(ready, live)
    except FileExistsError:
        assert ready.lstat().st_ino == candidate_inode
        checks["occupied_target"] = live_unchanged()
    else:
        raise AssertionError("Replaced an occupied Linux installation folder")

    # 8. Separate child exits abruptly in the gap between moving old live -> backup and promoting ready -> live
    interrupted = _run_interrupted_move(live, backup, home)
    assert interrupted.returncode == 23 and not os.path.lexists(live)
    assert backup.lstat().st_ino == original_inode
    old.check(backup)
    move_exclusive(backup, live)
    checks["interrupted_before_promotion"] = live_unchanged()

    def promote() -> None:
        live_unchanged()
        new.check(ready)
        move_exclusive(live, backup)
        try:
            move_exclusive(ready, live)
            assert live.lstat().st_ino == candidate_inode and backup.lstat().st_ino == original_inode
            checks["replacement"] = new.check(live)
            checks["prior_retained"] = old.check(backup)
        except BaseException:
            if not os.path.lexists(live) and os.path.lexists(backup):
                move_exclusive(backup, live)
            raise

    def restore() -> Path:
        old.check(backup)
        new.check(live)
        move_exclusive(live, returned)
        move_exclusive(backup, live)
        assert live.lstat().st_ino == original_inode and returned.lstat().st_ino == candidate_inode
        checks["rollback"] = live_unchanged()
        checks["candidate_retained"] = new.check(returned)
        return new.inspector

    data = None
    cancellation_populated = None
    interrupted_promotion = None
    interrupted_return = None
    if handoff:
        os.environ["VARIANT1_RUST_HOST"] = str(live / HOST)
        sys.path.insert(0, str(checkout / "worker"))
        from tests.artifact_fixture import ContentAddressedArtifactStore
        from tests.host.test_host import loopback_provider
        from tests.profiles.test_electron_profile import desktop
        from tests.profiles.test_profile_check import snapshot
        from tests.profiles.test_profile_transition import check_chat
        from tests.packaging.test_release_handoff import (
            previous_chat,
            rehearse,
            rehearse_interrupted_install,
            reject_duplicates,
            turn,
        )

        # (a) Populated-profile cancellation proof (before prepare and before replacement)
        cancel_home = home / "Cancel populated"
        cancel_home.mkdir(mode=0o700)
        cancel_profile = desktop(cancel_home / "Previous profile Ω")
        with loopback_provider(cancel_home) as provider:
            shutil.copytree(cancel_home / "config", cancel_profile / "config")
            cancel_prompts = ["Before cancel Ω"]
            with previous_chat(cancel_profile, live / HOST, live) as (ws, session):
                sid = session["id"]
                check_chat(session, sid, [])
                assert not provider.calls
                turn(ws, sid, "initial", cancel_prompts[0])
            saved_artifact = ContentAddressedArtifactStore(
                str(cancel_profile / "data/astb/artifacts")
            ).put_bytes(
                b"cancel fixture", scope="chat:" + sid, kind="attachment", media_type="text/plain"
            )
            before_cancel = snapshot(cancel_profile)
            calls_before = len(provider.calls)

            cancel_before_dest = cancel_home / "Cancelled before prepare"
            assert plan_install(archive, checksum, cancel_before_dest, new, lambda _phase: False) is None
            assert not os.path.lexists(cancel_before_dest)
            live_unchanged()
            assert snapshot(cancel_profile) == before_cancel

            cancel_decisions: list[str] = []

            def stop_after_prepare(phase: str) -> bool:
                cancel_decisions.append(phase)
                return phase == "before_prepare"

            cancel_after_dest = cancel_home / "Cancelled before replacement Ω"
            assert plan_install(archive, checksum, cancel_after_dest, new, stop_after_prepare) is None
            assert cancel_decisions == ["before_prepare", "after_prepare"]
            new.check(cancel_after_dest)
            shutil.rmtree(cancel_after_dest)
            live_unchanged()
            assert snapshot(cancel_profile) == before_cancel

            with previous_chat(cancel_profile, live / HOST, live) as (ws, session):
                check_chat(session, sid, cancel_prompts)
                rejected_cancel = reject_duplicates(ws, sid, "initial")
            assert rejected_cancel == 1
            assert len(provider.calls) == calls_before

        cancellation_populated = {
            "profile_unchanged_after_cancel_before_prepare": True,
            "profile_unchanged_after_cancel_before_replacement": True,
            "live_app_unchanged": True,
            "chat_intact": True,
            "turns": len(cancel_prompts),
            "messages": 2,
            "rejected_duplicates": rejected_cancel,
            "provider_calls": calls_before,
            "extra_provider_calls": 0,
            "artifact_bytes": saved_artifact.bytes,
        }

        # (b) Populated-profile interrupted promotion proof via shared hook on fresh isolated folders
        ip_root = home / "Interrupted promotion"
        ip_root.mkdir(mode=0o700)
        live_ip = ip_root / "VARIANT-1 Native"
        backup_ip = ip_root / "Previous Ω"
        ready_ip = ip_root / "Candidate 東京"
        working_ip = home / "Handoff Interrupted Promotion"
        working_ip.mkdir(mode=0o700)

        shutil.copytree(old.app, live_ip, symlinks=True)
        orig_ip_inode = live_ip.lstat().st_ino
        old.check(live_ip)
        unpack(archive, checksum, ready_ip, new)
        cand_ip_inode = ready_ip.lstat().st_ino
        ip_events: dict[str, object] = {}

        def interrupt_and_restore_promotion() -> None:
            assert live_ip.lstat().st_ino == orig_ip_inode
            old.check(live_ip)
            new.check(ready_ip)

            proc = _run_interrupted_move(live_ip, backup_ip, ip_root)
            assert proc.returncode == 23
            assert not os.path.lexists(live_ip)
            assert backup_ip.lstat().st_ino == orig_ip_inode
            assert ready_ip.lstat().st_ino == cand_ip_inode
            old.check(backup_ip)
            candidate_tree = new.check(ready_ip)

            move_exclusive(backup_ip, live_ip)
            assert not os.path.lexists(backup_ip)
            assert live_ip.lstat().st_ino == orig_ip_inode
            recovered_tree = old.check(live_ip)

            ip_events["interrupted_exit_code"] = proc.returncode
            ip_events["live_absent_after_interrupt"] = True
            ip_events["operator_recovery"] = recovered_tree
            ip_events["candidate_retained"] = candidate_tree

        ip_data = rehearse_interrupted_install(
            working_ip,
            live_ip,
            new.inspector,
            interrupt_and_restore_promotion,
        )
        assert ip_data["reopened_previous"] is True
        assert ip_data["messages"] == 2
        assert ip_data["provider_calls"] == 2
        assert ip_data["cell_executions"] == 1
        assert ip_data["rejected_duplicates"] == 1
        assert ip_data["verified_receipts"] == {
            "run_settlements": 1,
            "budget_events": 1,
            "budget_charges": 1,
            "tool_admissions": 1,
            "tool_outcomes": 1,
        }
        assert ip_data["retained_artifacts"]["objects"] >= 1
        assert ip_data["retained_artifacts"]["grants"] >= 1
        assert ip_data["backup_unchanged"] is True
        assert old.check(live_ip) == old.stage["tree_sha256"]
        assert new.check(ready_ip) == new.stage["tree_sha256"]
        interrupted_promotion = {**ip_events, "handoff": ip_data}

        # (c) Clean rollback proof
        working = home / "Handoff"
        working.mkdir(mode=0o700)
        data = rehearse(
            working,
            live,
            previous_host=live / HOST,
            previous_package=live,
            install_candidate=promote,
            restore_previous=restore,
        )

        # (d) Interrupted return proof on fresh isolated folders
        ir_root = home / "Interrupted return"
        ir_root.mkdir(mode=0o700)
        live_ir = ir_root / "VARIANT-1 Native"
        backup_ir = ir_root / "Previous Ω"
        ready_ir = ir_root / "Candidate 東京"
        returned_ir = ir_root / "After rollback"
        working_ir = home / "Handoff Interrupted Return"
        working_ir.mkdir(mode=0o700)

        shutil.copytree(old.app, live_ir, symlinks=True)
        orig_ir_inode = live_ir.lstat().st_ino
        old.check(live_ir)
        unpack(archive, checksum, ready_ir, new)
        cand_ir_inode = ready_ir.lstat().st_ino
        ir_events: dict[str, object] = {}

        def promote_ir() -> None:
            assert live_ir.lstat().st_ino == orig_ir_inode
            old.check(live_ir)
            new.check(ready_ir)
            move_exclusive(live_ir, backup_ir)
            move_exclusive(ready_ir, live_ir)
            assert live_ir.lstat().st_ino == cand_ir_inode and backup_ir.lstat().st_ino == orig_ir_inode
            ir_events["replacement"] = new.check(live_ir)
            ir_events["prior_retained"] = old.check(backup_ir)

        def restore_interrupted() -> Path:
            old.check(backup_ir)
            new.check(live_ir)
            profile_names = ("Previous profile Ω", "Working copy 東京", "Before rollback")
            before_snapshots = {name: snapshot(working_ir / name) for name in profile_names}

            proc = _run_interrupted_move(live_ir, returned_ir, ir_root)
            assert proc.returncode == 23
            assert not os.path.lexists(live_ir)
            assert returned_ir.lstat().st_ino == cand_ir_inode
            assert backup_ir.lstat().st_ino == orig_ir_inode
            old.check(backup_ir)
            new.check(returned_ir)
            assert {name: snapshot(working_ir / name) for name in profile_names} == before_snapshots

            # Explicit operator recovery after verifying backup_ir
            move_exclusive(backup_ir, live_ir)
            assert live_ir.lstat().st_ino == orig_ir_inode
            recovered_tree = old.check(live_ir)
            assert {name: snapshot(working_ir / name) for name in profile_names} == before_snapshots

            ir_events["interrupted_exit_code"] = proc.returncode
            ir_events["live_absent_after_interrupt"] = True
            ir_events["profiles_unchanged_after_interrupt"] = True
            ir_events["operator_recovery"] = recovered_tree
            ir_events["candidate_retained"] = new.check(returned_ir)
            return new.inspector

        ir_data = rehearse(
            working_ir,
            live_ir,
            previous_host=live_ir / HOST,
            previous_package=live_ir,
            install_candidate=promote_ir,
            restore_previous=restore_interrupted,
        )
        assert ir_data["turns"] == 3 and ir_data["messages"] == 6
        assert ir_data["verified_receipts"] == {
            "run_settlements": 2,
            "budget_events": 2,
            "budget_charges": 2,
            "tool_admissions": 1,
            "tool_outcomes": 1,
        }
        assert ir_data["retained_artifacts"]["grants"] >= 1
        assert ir_data["retained_artifacts"]["objects"] >= 1
        assert ir_data["cell_executions"] == 1
        assert ir_data["rollback_cell_executions"] == 1
        assert ir_data["rejected_duplicates"] == 5
        assert ir_data["original_unchanged"] is True and ir_data["backup_unchanged"] is True
        assert old.check(live_ir) == old.stage["tree_sha256"]
        assert new.check(returned_ir) == new.stage["tree_sha256"]
        interrupted_return = {**ir_events, "handoff": ir_data}
    else:
        promote()
        restore()

    assert old.check(live) == old.check(old.app)
    assert new.check(returned) == new.check(new.app)
    assert digest(archive) == checksum
    return {
        "archive_sha256": checksum,
        "archive_bytes": archive.stat().st_size,
        "contents": contents,
        "checks": checks,
        "data": data,
        "clean_rollback": data,
        "cancellation_populated": cancellation_populated,
        "interrupted_promotion": interrupted_promotion,
        "interrupted_return": interrupted_return,
        "source_apps_unchanged": True,
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    for side in ("previous", "candidate"):
        for option in ("app", "host", "record", "host-sha256", "tree-sha256"):
            parser.add_argument(
                f"--{side}-{option}",
                required=True,
                type=str if option.endswith("sha256") else Path,
            )
    parser.add_argument("--checkout", type=Path, default=ROOT, help="trusted VARIANT-1 checkout root")
    parser.add_argument("--with-handoff", action="store_true", help="also run packaged hosts and workers across upgrade and rollback")
    parser.add_argument("--out", type=Path, required=True, help="new JSON report path outside both applications")
    args = parser.parse_args()

    if sys.platform != "linux" or platform.machine().lower() not in ("x86_64", "amd64") or os.geteuid() == 0:
        parser.error("Run as a normal user on Linux x86_64")
    if not sys.flags.isolated or not sys.dont_write_bytecode or not __debug__:
        parser.error("Run the checkout Python with -IB and assertions enabled")

    checkout = args.checkout.resolve(strict=True)
    if not (checkout / "worker/tests/packaging/test_release_handoff.py").is_file():
        parser.error("Supply --checkout pointing to the VARIANT-1 repository root")

    old, new = (Package.load(args, side) for side in ("previous", "candidate"))
    assert old.stage["tree_sha256"] != new.stage["tree_sha256"]
    assert old.stage["host_sha256"] != new.stage["host_sha256"]
    assert not old.app.is_relative_to(new.app) and not new.app.is_relative_to(old.app)
    assert args.out.is_absolute() and args.out.parent.resolve(strict=True) == args.out.parent
    assert not os.path.lexists(args.out)
    for app in (old.app, new.app):
        assert not any(
            item.is_relative_to(app)
            for item in (args.out, old.inspector, new.inspector, old.record, new.record)
        )

    base_tmp_raw = os.environ.get("TMPDIR") or os.environ.get("TMP") or os.environ.get("TEMP")
    base_tmp = Path(base_tmp_raw).resolve(strict=True) if base_tmp_raw else None
    if base_tmp is not None:
        assert not base_tmp.is_relative_to(checkout)

    os.umask(0o077)
    initial_cwd = Path.cwd()
    with tempfile.TemporaryDirectory(prefix="v1-linux-install-", dir=base_tmp) as directory:
        home = Path(directory).resolve(strict=True)
        assert not home.is_relative_to(checkout)
        assert not home.is_relative_to(old.app) and not home.is_relative_to(new.app)
        (home / "Home").mkdir(mode=0o700)
        (home / "Tmp").mkdir(mode=0o700)
        os.environ.clear()
        os.environ.update(
            PATH="/usr/bin:/bin:/usr/sbin:/sbin",
            LANG="C.UTF-8",
            LC_ALL="C.UTF-8",
            NO_PROXY="127.0.0.1,localhost",
            no_proxy="127.0.0.1,localhost",
            PIP_NO_INDEX="1",
            VARIANT1_CUA_DRIVER="disabled",
        )
        for key in (
            "HOME",
            "USERPROFILE",
            "XDG_CACHE_HOME",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
        ):
            os.environ[key] = str(home / "Home")
        for key in ("TMP", "TEMP", "TMPDIR"):
            os.environ[key] = str(home / "Tmp")
        tempfile.tempdir = str(home / "Tmp")
        os.chdir(home)
        try:
            result = exercise(home, checkout, old, new, args.with_handoff)
        finally:
            os.chdir(initial_cwd)

    assert not os.path.lexists(home)
    report = {
        "schema": "variant1.linux-manual-install.v1",
        "platform": "linux-x86_64",
        "previous": old.stage,
        "candidate": new.stage,
        "format": "private-tar-gz",
        "same_version": old.stage["version"] == new.stage["version"],
        "manual_folder_replacement": True,
        "installed_updater": False,
        "gui": False,
        "update_feed": False,
        "scratch_removed": True,
        "profile_inspector_sha256": new.stage["host_sha256"] if args.with_handoff else None,
        **result,
    }
    raw = (json.dumps(report, indent=2, sort_keys=True) + "\n").encode("utf-8")
    with args.out.open("xb") as stream:
        stream.write(raw)
    print(
        json.dumps(
            {
                "report_sha256": hashlib.sha256(raw).hexdigest(),
                "archive_sha256": result["archive_sha256"],
                "checks": len(result["checks"]),
            }
        )
    )


if __name__ == "__main__":
    main()

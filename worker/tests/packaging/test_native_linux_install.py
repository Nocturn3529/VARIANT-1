"""Unit tests for the deterministic Linux manual-install archive helper."""

from __future__ import annotations

import importlib.util
import os
from pathlib import Path
import stat
import sys
import time
from types import SimpleNamespace

import pytest

from tests import REPO_ROOT


pytestmark = pytest.mark.skipif(sys.platform != "linux", reason="Linux manual install helper")

SCRIPT = REPO_ROOT / "scripts/tests/test-native-linux-install.py"


def _load_helper():
    name = "test_native_linux_install_helper"
    cached = sys.modules.get(name)
    if cached is not None:
        return cached
    spec = importlib.util.spec_from_file_location(name, SCRIPT)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    try:
        spec.loader.exec_module(module)
    except BaseException:
        sys.modules.pop(name, None)
        raise
    return module


def _make_fake_app(root: Path) -> Path:
    root.mkdir(mode=0o700)
    (root / "bin").mkdir(mode=0o700)
    (root / "config").mkdir(mode=0o700)
    for rel, content in (
        ("variant1-desktop", b"#!/bin/sh\nexit 0\n"),
        ("bin/variant1-host", b"fake-host-binary"),
        ("bin/variant1-worker", b"fake-worker-binary"),
    ):
        path = root / rel
        path.write_bytes(content)
        path.chmod(0o755)
    (root / "package.json").write_text('{"version":"0.1.1-preview.4"}\n', encoding="utf-8")
    (root / "config/note.txt").write_text("hello linux\n", encoding="utf-8")
    (root / "config/note.txt").chmod(0o644)
    (root / "bin/libfoo.so.1").write_bytes(b"\x7fELFstub")
    os.symlink("libfoo.so.1", root / "bin/libfoo.so")
    return root


def _stub_package(app: Path) -> SimpleNamespace:
    checked: list[Path] = []

    def check(target: Path, *, blocked: bool = False) -> str:
        assert not blocked
        checked.append(target)
        return "stub-tree-sha256"

    return SimpleNamespace(app=app, check=check, checked=checked)


def test_make_archive_is_deterministic_across_clocks_and_filenames(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    helper = _load_helper()
    app = _make_fake_app(tmp_path / "app")
    package = _stub_package(app)

    archive_a = tmp_path / "first-name.tar.gz"
    archive_b = tmp_path / "second-completely-different-name.tar.gz"

    monkeypatch.setattr(time, "time", lambda: 1_700_000_000.0)
    sha_a, contents_a = helper.make_archive(package, archive_a)

    monkeypatch.setattr(time, "time", lambda: 1_899_999_999.0)
    sha_b, contents_b = helper.make_archive(package, archive_b)

    bytes_a = archive_a.read_bytes()
    bytes_b = archive_b.read_bytes()
    assert sha_a == sha_b
    assert contents_a == contents_b
    assert bytes_a == bytes_b

    # Verify RFC 1952 gzip header: ID1/ID2, CM=deflate, FNAME cleared, MTIME=0
    assert bytes_a[:2] == b"\x1f\x8b"
    assert bytes_a[2] == 8
    assert (bytes_a[3] & 0x08) == 0, "gzip FNAME flag must be cleared"
    assert bytes_a[4:8] == b"\x00\x00\x00\x00", "gzip MTIME must be zero"

    # Exclusive creation ('xb') must refuse overwriting an existing archive
    with pytest.raises(FileExistsError):
        helper.make_archive(package, archive_a)


def test_make_archive_and_unpack_preserve_contents_symlink_and_modes(tmp_path: Path) -> None:
    helper = _load_helper()
    app = _make_fake_app(tmp_path / "app")
    package = _stub_package(app)
    archive = tmp_path / "candidate.tar.gz"

    checksum, made = helper.make_archive(package, archive)

    bad_dest = tmp_path / "must-not-exist"
    with pytest.raises(ValueError, match="Archive digest mismatch"):
        helper.unpack(archive, "0" * 64, bad_dest, package)
    assert not os.path.lexists(bad_dest)

    dest = tmp_path / "extracted"
    unpacked = helper.unpack(archive, checksum, dest, package)
    assert unpacked == made
    assert package.checked == [dest.resolve(strict=True)]

    for rel in ("variant1-desktop", "bin/variant1-host", "bin/variant1-worker"):
        extracted = dest / rel
        assert extracted.read_bytes() == (app / rel).read_bytes()
        assert stat.S_IMODE(extracted.lstat().st_mode) == 0o700
        assert not extracted.samefile(app / rel)

    note = dest / "config/note.txt"
    assert note.read_text(encoding="utf-8") == "hello linux\n"
    assert stat.S_IMODE(note.lstat().st_mode) == 0o600
    assert not note.samefile(app / "config/note.txt")

    link = dest / "bin/libfoo.so"
    assert link.is_symlink()
    assert os.readlink(link) == "libfoo.so.1"
    assert link.resolve(strict=True) == (dest / "bin/libfoo.so.1").resolve(strict=True)


def test_move_exclusive_and_interrupted_move_recovery(tmp_path: Path) -> None:
    helper = _load_helper()
    src = (tmp_path / "live").resolve()
    occupied = (tmp_path / "occupied").resolve()
    dst = (tmp_path / "returned").resolve()
    src.mkdir(mode=0o700)
    (src / "marker").write_text("ok", encoding="utf-8")
    occupied.mkdir(mode=0o700)
    inode = src.lstat().st_ino

    with pytest.raises(FileExistsError):
        helper.move_exclusive(src, occupied)
    assert src.lstat().st_ino == inode

    proc = helper._run_interrupted_move(src, dst, tmp_path.resolve())
    assert proc.returncode == 23
    assert not os.path.lexists(src)
    assert dst.lstat().st_ino == inode

    helper.move_exclusive(dst, src)
    assert not os.path.lexists(dst)
    assert src.lstat().st_ino == inode
    assert (src / "marker").read_text(encoding="utf-8") == "ok"

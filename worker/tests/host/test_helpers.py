"""Short-lived file operations and cleanup never start the host or a real container."""

from concurrent.futures import ThreadPoolExecutor
import errno
import os
from pathlib import Path
import subprocess
import sys

import pytest

from tests.host.test_host import BINARY


pytestmark = pytest.mark.skipif(not BINARY, reason="requires native Rust host")
FILE = "--workbench-file"
CLEANUP = "--cleanup-searxng"


def run(tmp_path, *args):
    paths = ("SystemRoot", "SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT", "LANG", "LC_ALL")
    env = {
        **{key: os.environ[key] for key in paths if key in os.environ},
        "HOME": str(tmp_path), "USERPROFILE": str(tmp_path), "PATH": str(tmp_path / "empty"),
        "VARIANT1_DATA_DIR": str(tmp_path), "VARIANT1_RUST_HOST_MODE": "native",
    }
    result = subprocess.run([BINARY, *args], cwd=tmp_path, env=env, capture_output=True, timeout=8)
    assert not result.stdout
    assert not (tmp_path / "backend.json").exists()
    return result


def test_cli_rename_does_not_replace_a_competing_writer(tmp_path):
    target = tmp_path / "new Δ.txt"
    sources = [tmp_path / f"source-{number}" for number in range(6)]
    for path in sources:
        path.write_text(path.name)
    with ThreadPoolExecutor(max_workers=len(sources)) as pool:
        results = list(pool.map(lambda path: run(tmp_path, FILE, "rename", path, target), sources))
    assert sorted(result.returncode for result in results) == [0, 1, 1, 1, 1, 1]
    for path, result in zip(sources, results):
        if result.returncode == 0:
            assert not path.exists() and target.read_text() == path.name
        else:
            assert result.stderr.strip() == b"destination_exists"
            assert path.read_text() == path.name


def test_cli_case_change_preserves_the_right_entry(tmp_path):
    source = tmp_path / "Docs"
    source.mkdir()
    (source / "a").write_text("safe")
    renamed = tmp_path / "docs"
    assert run(tmp_path, FILE, "rename", source, renamed).returncode == 0
    assert [item.name for item in tmp_path.iterdir()] == ["docs"]
    assert (renamed / "a").read_text() == "safe"
    assert run(tmp_path, FILE, "rename", renamed, renamed).stderr.strip() == b"destination_exists"


@pytest.mark.skipif(os.name == "nt", reason="POSIX filenames")
def test_cli_preserves_native_filename_bytes_or_reports_filesystem_rejection(tmp_path):
    source = tmp_path / os.fsdecode(b"invalid-\xff")
    moved = tmp_path / "valid"
    try:
        source.write_bytes(b"test")
    except OSError as error:
        assert error.errno == errno.EILSEQ
        result = run(tmp_path, FILE, "rename", source, moved)
        assert result.returncode == 1 and b"panicked" not in result.stderr
        assert not moved.exists()
        return
    assert run(tmp_path, FILE, "rename", source, moved).returncode == 0
    assert moved.read_bytes() == b"test"


@pytest.mark.skipif(os.name == "nt", reason="symlinks require privileges on Windows")
def test_cli_refuses_to_overwrite_a_dangling_link(tmp_path):
    source = tmp_path / "original"
    source.write_bytes(b"test")
    dest = tmp_path / "symlink"
    dest.symlink_to("missing")
    result = run(tmp_path, FILE, "rename", source, dest)
    assert result.returncode == 1 and result.stderr.strip() == b"destination_exists"
    assert dest.is_symlink() and source.read_bytes() == b"test"


@pytest.mark.skipif(not sys.platform.startswith("linux"), reason="Linux staging API")
def test_cli_stage_keeps_extended_attributes_and_refuses_links(tmp_path):
    original, stage = tmp_path / "file", tmp_path / "stage"
    original.write_bytes(b"old")
    original.chmod(0o640)
    os.setxattr(original, "user.workbench", b"verified")
    stage.write_bytes(b"new")
    os.setxattr(stage, "user.extra", b"removed")
    assert run(tmp_path, FILE, "metadata", original, stage).returncode == 0
    assert original.stat().st_mode == stage.stat().st_mode
    assert stage.read_bytes() == b"new"
    assert os.getxattr(stage, "user.workbench") == b"verified"
    assert "user.extra" not in os.listxattr(stage)
    link = tmp_path / "alias"
    link.symlink_to(stage)
    assert run(tmp_path, FILE, "metadata", original, link).returncode == 1
    original.chmod(0o4640)
    assert run(tmp_path, FILE, "metadata", original, stage).returncode == 1


def test_cli_invalid_usage_and_empty_cleanup_are_passive(tmp_path):
    for args in [(FILE,), (FILE, "rename", tmp_path, "relative"), (FILE, "other", tmp_path, tmp_path),
                 (CLEANUP,), (CLEANUP, "relative"), (CLEANUP, tmp_path, tmp_path)]:
        assert run(tmp_path, *args).returncode == 2
    assert run(tmp_path, CLEANUP, tmp_path).returncode == 0
    assert list(Path(tmp_path).iterdir()) == []

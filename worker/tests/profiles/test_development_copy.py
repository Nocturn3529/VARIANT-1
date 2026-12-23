"""Copy only the development profile inside a stopped checkout."""

import json
import os
import shutil
import subprocess

import pytest

from tests.host.test_host import BINARY, provider
from tests.profiles.test_profile_check import check, snapshot
from tests.profiles.test_profile_handoff import open_profile


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
DIRECTORIES = {"config", "models", "data", "attachments", "artifacts", "terminals"}


def _run(root, operation, *args, blocked=False, active=False):
    before = None if active else snapshot(root)
    result = subprocess.run(
        [BINARY, f"--{operation}-development-profile", root, *args],
        cwd=root.parent, capture_output=True, timeout=30, text=True,
        env={"HOME": str(root.parent), "USERPROFILE": str(root.parent), "PATH": os.environ["PATH"]},
    )
    if before is not None:
        assert snapshot(root) == before
    assert not result.stderr
    assert result.returncode == int(blocked), result.stdout
    assert str(root.parent) not in result.stdout and "private-sentinel" not in result.stdout
    report = json.loads(result.stdout)
    assert report["schema"] == f"variant1.profile-{operation}.v1"
    if blocked:
        assert report["status"] == "blocked"
        assert set(report) == {"schema", "status", "reason"}
    else:
        assert report["status"] in {"ok", "review"}
        assert report["profile_scope"] == "development"
        assert set(report["included_directories"]) == {d for d in DIRECTORIES if (root / d).is_dir()}
        assert ("development_runtime_excluded" in report["warnings"]) == (root / "runtime").exists()
    return report


@pytest.fixture
def checkout(tmp_path):
    root = tmp_path / "project Ω"
    for name in DIRECTORIES | {"node_modules", "runtime", "runtimes", "backend", "worker", "logs", ".git", ".codex"}:
        (root / name).mkdir(parents=True)
        (root / name / "private-sentinel").write_text(name)
    (root / "config" / "llm_config.json").write_text('{"cloud":{"keys":{}}}')
    (root / "data" / "empty").mkdir()
    for name in ("main.js", ".env", "README.md", "sample.sqlite3"):
        (root / name).write_text("private-sentinel")
    return root, tmp_path / "separate copy"


def test_missing_roots_stay_absent_from_the_report_and_copy(checkout):
    source, target = checkout
    (source / "models" / "private-sentinel").unlink()
    (source / "models").rmdir()
    (source / "runtime").rename(source / "runtime-old")
    _run(source, "check")
    _run(source, "copy", target)
    assert {p.name for p in target.iterdir()} == DIRECTORIES - {"models"}


def test_only_the_declared_profile_roots_are_copied_and_all_target_files_are_verified(checkout):
    source, target = checkout
    if os.name == "posix":
        (source / "node_modules" / "workspace").symlink_to(source, target_is_directory=True)
        (source / "target").symlink_to(source / "worker", target_is_directory=True)
    report = _run(source, "copy", target)
    assert report["created"] is True
    assert {p.name for p in target.iterdir()} == DIRECTORIES
    assert (target / "data" / "empty").is_dir()
    for name in DIRECTORIES:
        assert (target / name / "private-sentinel").read_text() == name
    assert report["verified_copy"]["files"] == 7
    before = snapshot(target)
    (source / ".env").write_text("changed outside profile")
    assert _run(source, "check", "--verify-copy", target)["verified_copy"] == report["verified_copy"]
    assert snapshot(target) == before
    assert check(source, copy=target, blocked=True)["reason"] == "copy_unverified"
    (target / "extra").write_text("extra")
    assert _run(source, "check", "--verify-copy", target, blocked=True)["reason"] == "copy_unverified"
    (target / "extra").unlink()
    (source / "models" / "private-sentinel").write_text("update")
    assert _run(source, "check", "--verify-copy", target, blocked=True)["reason"] == "copy_unverified"
    assert (target / "models" / "private-sentinel").read_text() == "models"
    assert _run(source, "copy", target, blocked=True)["reason"] == "copy_destination_unavailable"


@pytest.mark.parametrize("problem", ["file", "symlink", "hardlink", "connection", "nested"])
def test_unsafe_or_active_development_copy_never_publishes(checkout, problem):
    source, target = checkout
    if problem == "file":
        shutil.rmtree(source / "models")
        (source / "models").write_text("private-sentinel")
    elif problem == "symlink":
        if os.name != "posix":
            pytest.skip("POSIX link fixture")
        (source / "data" / "linked").symlink_to(source / ".env")
    elif problem == "hardlink":
        os.link(source / ".env", source / "attachments" / "linked")
    elif problem == "connection":
        (source / "backend.json").write_text("{}")
    else:
        target = source / "partial"
    _run(source, "copy", target, blocked=True)
    assert not target.exists()
    assert not list(target.parent.glob(".variant1-profile-*"))


def test_real_source_checkout_can_be_tried_separately_without_changing_original(
    tmp_path, provider, monkeypatch,
):
    root = tmp_path / "checkout"
    target = tmp_path / "trial"
    root.mkdir()
    shutil.copytree(tmp_path / "config", root / "config")
    (root / "main.js").write_text("private-sentinel")
    with open_profile(root, "source", monkeypatch) as (_, session):
        sid = session["id"]
        assert _run(root, "copy", target, blocked=True, active=True)["reason"] == "profile_busy_or_unsafe"
        assert not target.exists()
    initial = snapshot(root)
    assert _run(root, "check", "--verify-upgrade")["host_locks_verified"]
    _run(root, "copy", target)
    assert not (target / "main.js").exists()
    assert _run(root, "check", "--verify-copy", target, "--verify-upgrade")["verified_copy"]
    with open_profile(target, "native", monkeypatch) as (_, session):
        assert session["id"] == sid
    assert _run(root, "check", "--verify-history", target)["verified_history"]
    assert snapshot(root) == initial
    assert not provider.calls

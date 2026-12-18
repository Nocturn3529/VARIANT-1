"""Offline installation checks run the staged Rust host without starting a desktop or worker."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

import pytest

from tests.test_rust_host import BINARY, ROOT
from tests.test_rust_host_packaged import SUFFIX, WORKER, bundle, copy_package

pytestmark = pytest.mark.skipif(not BINARY, reason="requires a Rust host")

RESOURCES = (
    "config/TOOLS.md", "config/llm_config.default.json", "config/messaging.default.json",
    "config/prompts/subagent.txt", "config/searxng/settings.yml", "config/tools.default.json",
    "LICENSE", "THIRD_PARTY_NOTICES.md",
)


def inspect(host, home, *args, code=0):
    profile = home / "unused profile"
    env = {k: os.environ[k] for k in ("PATH", "SYSTEMROOT", "WINDIR") if k in os.environ}
    env.update(HOME=str(home), USERPROFILE=str(home), VARIANT1_NATIVE_DATA_DIR=str(profile),
               VARIANT1_DATA_DIR=str(profile), VARIANT1_RUST_HOST_MODE="adapter",
               VARIANT1_RUST_GOOGLE_OAUTH_CLIENT=str(home / "never-open"))
    result = subprocess.run([host, "--check-installation", *args], env=env, cwd=home,
                            capture_output=True, text=True, timeout=45)
    assert result.returncode == code, result.stderr
    assert not result.stderr and str(home) not in result.stdout and not profile.exists()
    if code == 2:
        assert not result.stdout
        return None
    report = json.loads(result.stdout)
    assert report["schema"] == "variant1.installation-check.v1"
    if code:
        assert report["status"] == "blocked"
        assert set(report) == {"schema", "status", "reason"}
    return report


def prepare(root):
    for name in RESOURCES:
        output = root / name
        output.parent.mkdir(exist_ok=True, parents=True)
        shutil.copyfile(ROOT / name, output)
    if sys.platform == "darwin":
        (root.parent / "Info.plist").write_bytes(b"fixture")
        (root / "icon.icns").write_bytes(b"fixture")
        root = root.parent / "MacOS"
        root.mkdir()
    ui = root / ("variant1-desktop" + SUFFIX)
    ui.write_bytes(b"synthetic desktop, never executed")
    ui.chmod(0o700)
    return ui


def digest(path):
    with Path(path).open("rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def test_installation_rejects_unsafe_layout_and_unmatched_resources(bundle, tmp_path):
    root, host, _ = bundle
    for args in [("--verify",), ("--desktop-sha256",), ("--desktop-sha256", "A" * 64)]:
        inspect(host, tmp_path, *args, code=2)
    assert inspect(host, tmp_path, code=1)["reason"] in ("installation_unavailable", "desktop_unverified")
    ui = prepare(root)
    assert inspect(host, tmp_path, "--desktop-sha256", "0" * 64, code=1)["reason"] == "desktop_unverified"
    prompt = root / "config/prompts/subagent.txt"
    prompt.write_bytes(b"private-sentinel")
    assert inspect(host, tmp_path, code=1)["reason"] == "resources_unverified"
    shutil.copyfile(ROOT / "config/prompts/subagent.txt", prompt)
    if os.name != "nt":
        prompt.unlink()
        prompt.symlink_to(ROOT / "config/prompts/subagent.txt")
        assert inspect(host, tmp_path, code=1)["reason"] == "resources_unverified"
        prompt.unlink()
        shutil.copyfile(ROOT / "config/prompts/subagent.txt", prompt)
    assert inspect(host, tmp_path, "--desktop-sha256", digest(ui), code=1)["reason"] == "runtime_unverified"


@pytest.mark.skipif(not WORKER, reason="requires a frozen CPython worker")
def test_relocated_installation_matches_exact_desktop_and_worker_offline(bundle, tmp_path):
    root, host, worker = bundle
    ui = prepare(root)
    copy_package(worker)
    digest_arg = ("--desktop-sha256", digest(ui))
    review = inspect(host, tmp_path)
    assert review["status"] == "review" and review["desktop_verified"] is False
    checked = inspect(host, tmp_path, *digest_arg)
    assert checked == dict(review, status="ok", desktop_verified=True)
    assert checked["resources"] == len(RESOURCES)
    assert checked["desktop_sha256"] == digest(ui)
    assert checked["host_sha256"] == digest(host)
    assert checked["worker_sha256"] == digest(worker)
    manifest = json.loads(worker.with_name("variant1-worker.json").read_bytes())
    assert checked["runtime_sha256"] == manifest["runtime_sha256"]
    assert checked["worker_contract_sha256"] == manifest["contract_sha256"]
    ui.write_bytes(b"changed desktop")
    assert inspect(host, tmp_path, *digest_arg, code=1)["reason"] == "desktop_unverified"
    worker.write_bytes(b"damaged")
    assert inspect(host, tmp_path, code=1)["reason"] == "runtime_unverified"

"""Select the application data under a stopped installed Electron userData directory."""

import json
import os
import shutil
import subprocess

import pytest

from tests.host.test_host import BINARY, frame, provider, running, submit
from tests.packaging.test_packaged import WORKER, bundle, copy_package
from tests.profiles.test_profile_check import snapshot
from tests.profiles.test_profile_handoff import open_profile


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")
DIRECTORIES = {"config", "models", "data", "attachments", "artifacts", "terminals"}


def selected(binary, profile, action, *args, rejected=None):
    result = subprocess.run(
        [binary, f"--{action}-electron-profile", profile, *args],
        cwd=profile.parent, capture_output=True, text=True, timeout=45,
        env={"HOME": str(profile.parent), "USERPROFILE": str(profile.parent), "PATH": os.environ["PATH"]},
    )
    assert result.returncode == int(bool(rejected)), result.stdout
    assert not result.stderr and str(profile.parent) not in result.stdout and "sensitive" not in result.stdout
    report = json.loads(result.stdout)
    assert report["schema"] == f"variant1.profile-{action}.v1"
    if rejected:
        assert report == {"schema": report["schema"], "status": "blocked", "reason": rejected}
    else:
        assert report["profile_scope"] == "electron"
        assert report["status"] in ("ok", "review")
        assert set(report["included_directories"]) == {p for p in DIRECTORIES if (profile / p).is_dir()}
    return report


def desktop(path):
    path.mkdir()
    for directory in ("GPUCache", "Network", "Local Storage", "runtime", "runtimes", "logs"):
        store = path / directory
        store.mkdir()
        (store / "sensitive").write_bytes(b"unrelated")
    (path / "Preferences").write_bytes(b"sensitive")
    if os.name == "posix":
        (path / "GPUCache" / "link").symlink_to(path, target_is_directory=True)
        (path / "runtime" / "python").symlink_to(path.parent / "unavailable")
    return path


@pytest.fixture
def profiles(tmp_path):
    source = desktop(tmp_path / "VARIANT-1 東京")
    for folder in DIRECTORIES:
        (source / folder).mkdir()
        (source / folder / "payload").write_text("sensitive " + folder)
    (source / "config/llm_config.json").write_text("{}")
    return source, tmp_path / "new trial"


def test_only_application_folders_are_included_and_the_entire_destination_is_checked(profiles):
    source, copy = profiles
    initial = snapshot(source)
    report = selected(BINARY, source, "copy", copy)
    assert report["created"] and "electron_runtime_excluded" in report["warnings"]
    assert {item.name for item in copy.iterdir()} == DIRECTORIES
    for folder in DIRECTORIES:
        assert (copy / folder / "payload").read_text() == "sensitive " + folder
    verified = selected(BINARY, source, "check", "--verify-copy", copy)
    assert verified["verified_copy"] == report["verified_copy"]
    assert snapshot(source) == initial
    (source / "Preferences").write_bytes(b"changed cache")
    selected(BINARY, source, "check", "--verify-copy", copy)
    (copy / "extra").touch()
    selected(BINARY, source, "check", "--verify-copy", copy, rejected="copy_unverified")
    (copy / "extra").unlink()
    (copy / "models/payload").write_text("altered content")
    selected(BINARY, source, "check", "--verify-copy", copy, rejected="copy_unverified")
    selected(BINARY, source, "copy", copy, rejected="copy_destination_unavailable")


@pytest.mark.parametrize(("name", "reason"), [
    ("SingletonLock", "electron_owner_unverified"),
    ("SingletonSocket", "electron_owner_unverified"),
    ("backend.json", "connection_record_present"),
    ("data/linked", "copy_source_unavailable"),
])
def test_owner_evidence_and_unsafe_inputs_fail_before_publication(profiles, name, reason):
    source, copy = profiles
    entry = source / name
    if name == "data/linked":
        os.link(source / "Preferences", entry)
    elif os.name == "posix" and name.startswith("Singleton"):
        entry.symlink_to(source.parent / "missing")
    else:
        entry.write_text("{}")
    before = snapshot(source)
    selected(BINARY, source, "copy", copy, rejected=reason)
    assert snapshot(source) == before
    assert not copy.exists() and not list(copy.parent.glob(".variant1-profile-*"))


@pytest.mark.skipif(not WORKER, reason="requires a packaged worker")
def test_relocated_host_copies_a_stopped_source_profile_and_opens_only_the_copy(
    tmp_path, monkeypatch, provider, bundle,
):
    root, binary, worker = bundle
    source = desktop(tmp_path / "Electron Ω")
    trial = tmp_path / "trial"
    shutil.copytree(tmp_path / "config", source / "config")
    assert not (root / "worker").exists()
    assert not (root / "backend").exists()
    with open_profile(source, "source", monkeypatch) as (ws, session):
        selected(binary, source, "copy", trial, rejected="profile_busy_or_unsafe")
        assert not trial.exists()
        sid = session["id"]
        submit(ws, sid, "before", "test Ω")
        run = frame(ws, "start", ticket_id="before")["run_id"]
        reply = frame(ws, "done", run_id=run, durable=True, status="ok")["text"]
        frame(ws, "run:settled", run_id=run)
    before = snapshot(source)
    assert selected(binary, source, "check", "--verify-upgrade")["host_locks_verified"]
    selected(binary, source, "copy", trial)
    assert selected(binary, source, "check", "--verify-copy", trial, "--verify-upgrade")["verified_copy"]
    copy_package(worker)
    with running(trial, mode="native", packaged_trial=True) as host:
        with host.ws() as ws:
            frame(ws, "hello", trial_profile=True)
            ws.send('{"type":"chat:sessions"}')
            assert frame(ws, "chat:sessions")["active_id"] == sid
            ws.send(json.dumps({"type": "chat:session:get", "id": sid}))
            messages = frame(ws, "chat:session")["session"]["messages"]
            assert [m["text"] for m in messages] == ["test Ω", reply]
        host.shutdown()
    report = selected(binary, source, "check", "--verify-history", trial)
    assert report["verified_history"] and report["verified_receipts"]
    assert snapshot(source) == before and len(provider.calls) == 1

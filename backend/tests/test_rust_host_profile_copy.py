"""Verify a separate pre-switch copy without opening either profile for recovery."""

import json
import os
import shutil
import subprocess

import pytest

from tests.test_rust_host import BINARY, frame, native_session, provider, running, submit
from tests.test_rust_host_profile_check import check, snapshot
from tests.test_rust_host_profile_handoff import open_profile, review
from tests.test_rust_host_reply_recovery import interrupt, interrupted_host, read_task, resume

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def transfer(source, destination, *, blocked=False, live=False):
    before = None if live else snapshot(source)
    result = subprocess.run(
        [BINARY, "--copy-profile", str(source), str(destination)],
        cwd=source.parent, capture_output=True, timeout=20, text=True,
        env={"HOME": str(source.parent), "USERPROFILE": str(source.parent), "PATH": os.environ["PATH"]},
    )
    assert result.returncode == int(blocked), result.stdout
    assert not result.stderr
    assert "private-sentinel" not in result.stdout and str(source.parent) not in result.stdout
    if before is not None:
        assert before == snapshot(source)
    report = json.loads(result.stdout)
    assert report["schema"] == "variant1.profile-copy.v1"
    if blocked:
        assert report["status"] == "blocked"
        assert set(report) == {"schema", "status", "reason"}
    else:
        assert report["created"] is True
        assert report["verified_copy"] == check(source, copy=destination)["verified_copy"]
    return report


@pytest.fixture
def pair(tmp_path):
    root, copy = tmp_path / "source", tmp_path / "backup Ω"
    (root / "config").mkdir(parents=True)
    (root / "config" / "llm_config.json").write_text('{"cloud":{"keys":{}}}')
    (root / "private-sentinel" / "empty").mkdir(parents=True)
    (root / "private-sentinel" / "large Ω").write_bytes(b"x" * (256 * 1024) + b"end")
    (root / "private-sentinel" / "blank").touch()
    shutil.copytree(root, copy)
    return root, copy


def test_independent_stopped_copy_counts_regular_files_without_printing_names(pair):
    root, copy = pair
    result = check(root, copy=copy)
    assert result["status"] == "review"
    assert "legacy_ownership_unverified" in result["warnings"]
    size = sum(p.stat().st_size for p in root.rglob("*") if p.is_file())
    assert result["verified_copy"] == {"files": 3, "bytes": size, "directories": 4}
    assert "verified_copy" not in check(root)


def test_transfer_preserves_schedule_warnings_without_running_tasks(pair):
    source, _ = pair
    tasks = source / "config" / "automations.json"
    target = source.parent / "new copy"
    tasks.write_text('{"tasks":[{"enabled":true}]}')
    assert transfer(source, target, blocked=True)["reason"] == "automation_settings_unavailable"
    assert not target.exists()
    tasks.write_text('{"tasks":[{"id":"private-sentinel","enabled":true,"prompt":"private-sentinel"}]}')
    report = transfer(source, target)
    assert "enabled_automations" in report["warnings"] and report["enabled_automations"] == 1
    assert check(target)["warnings"] == report["warnings"]
    assert (target / "config" / "automations.json").read_bytes() == tasks.read_bytes()
    assert not (target / "data").exists()


def test_transfer_is_private_independent_and_never_overwrites(pair):
    source, existing = pair
    target = source.parent / "new private-sentinel 東京"
    if os.name != "nt":
        (source / "private-sentinel" / "blank").chmod(0o700)
    report = transfer(source, target)
    assert report["status"] == "review"
    assert report["verified_copy"]["files"] == 3
    if os.name != "nt":
        assert target.stat().st_mode & 0o077 == 0
        assert (target / "private-sentinel" / "blank").stat().st_mode & 0o777 == 0o700
    for path in [source, existing, target, source / "nested", target / "missing" / "nested"]:
        before = snapshot(path) if path.exists() else None
        assert transfer(source, path, blocked=True)["reason"] == "copy_destination_unavailable"
        assert (snapshot(path) if path.exists() else None) == before
    (target / "private-sentinel" / "blank").write_bytes(b"new")
    assert (source / "private-sentinel" / "blank").read_bytes() == b""
    assert not list(source.parent.glob(".variant1-profile-*"))


@pytest.mark.parametrize("relative", [
    "data/.host-lifecycle.lock", "config/tools.json.lock", "data/astb/kernel-cells.sqlite3.owner.lock",
])
def test_transfer_reads_nonempty_owner_files_while_holding_their_locks(pair, relative):
    source, _ = pair
    target = source.parent / "new independent copy"
    marker = source / relative
    marker.parent.mkdir(parents=True, exist_ok=True)
    payload = b"previous owner\0" * 10000
    marker.write_bytes(payload)
    transfer(source, target)
    assert (target / relative).read_bytes() == marker.read_bytes() == payload
    (target / relative).write_bytes(b"x" * len(payload))
    check(source, copy=target, blocked=True)
    assert marker.read_bytes() == payload


@pytest.mark.parametrize("case", ["link", "hardlink", "destination_link", "owner", "corrupt"])
def test_copy_refuses_unsafe_entries_and_does_not_publish_partial_results(pair, case):
    source, existing = pair
    target = source.parent / "new"
    file = source / "private-sentinel" / "blank"
    if case in ("link", "destination_link") and os.name == "nt":
        pytest.skip("Symlinks may require an administrator")
    if case == "link":
        (source / "reference").symlink_to(existing, target_is_directory=True)
    elif case == "hardlink":
        os.link(file, source / "reference")
    elif case == "destination_link":
        target.symlink_to(existing, target_is_directory=True)
    elif case == "owner":
        (source / "backend.json").write_text('{"token":"private-sentinel"}')
    else:
        (source / "config" / "llm_config.json").write_bytes(b"[")
    before = snapshot(existing)
    transfer(source, target, blocked=True)
    assert not target.exists() or target.is_symlink()
    assert snapshot(existing) == before
    assert not list(source.parent.glob(".variant1-profile-*"))


def test_checkpoint_copy_can_finish_a_reply_without_reissuing_the_request(tmp_path, provider):
    source, target = tmp_path / "source", tmp_path / "trial"
    source.mkdir()
    shutil.copytree(tmp_path / "config", source / "config")
    with interrupted_host(source, "awaiting_transcript") as host:
        with host.ws() as ws:
            chat = native_session(ws)
            turn = interrupt(ws, chat)
            assert transfer(source, target, blocked=True, live=True)["reason"] == "profile_busy_or_unsafe"
            assert not target.exists()
        host.shutdown()
    before = snapshot(source)
    assert "pending_reply" in transfer(source, target)["warnings"]
    report = check(source, copy=target, upgrade=True)
    assert "pending_reply" in report["warnings"] and "astb" in report["verified_upgrades"]
    assert report["stores"]["astb"]["pending_replies"] == 1
    with running(target, mode="native") as host:
        with host.ws() as ws:
            assert native_session(ws) == chat
            task = read_task(ws, chat)
            assert task["task_id"] == turn["run_id"]
            assert resume(ws, task, "complete", expected="chat:recovered")["settled"]
            assert read_task(ws, chat) is None
        host.shutdown()
    assert len(provider.calls) == 1
    assert snapshot(source) == before and "pending_reply" in check(source)["warnings"]


@pytest.mark.parametrize("difference", [
    "empty", "added", "missing", "last_byte", "truncated", "same", "nested",
    "alias", "hardlink", "special", "kind",
])
def test_stale_partial_and_unsafe_copies_are_never_verified(pair, difference):
    root, copy = pair
    directory = copy / "private-sentinel"
    large = directory / "large Ω"
    if difference == "empty":
        (directory / "empty").rmdir()
    elif difference == "added":
        (directory / "extra").touch()
    elif difference == "missing":
        (directory / "blank").unlink()
    elif difference == "last_byte":
        with large.open("r+b") as stream:
            stream.seek(-1, os.SEEK_END)
            stream.write(b"!")
    elif difference == "truncated":
        large.write_bytes(b"x" * 64)
    elif difference == "same":
        copy = root
    elif difference == "nested":
        copy = copy.rename(root / "nested")
    elif difference == "kind":
        (directory / "blank").unlink()
        (directory / "blank").mkdir()
    elif difference in ("alias", "hardlink"):
        large.unlink()
        source = root / "private-sentinel" / large.name
        if difference == "alias":
            if os.name == "nt":
                pytest.skip("POSIX symlink fixture")
            large.symlink_to(source)
        else:
            os.link(source, large)
    else:
        if not hasattr(os, "mkfifo"):
            pytest.skip("POSIX FIFO fixture")
        large.unlink()
        os.mkfifo(large)
    assert check(root, copy=copy, blocked=True)["reason"] == "copy_unverified"


def test_rehearsal_uses_a_separate_copy_and_cannot_claim_the_stale_backup_matches(
    tmp_path, provider, monkeypatch,
):
    root, copy = tmp_path / "original", tmp_path / "copy"
    root.mkdir()
    shutil.copytree(tmp_path / "config", root / "config")
    transcript = []

    def send_once(ws, chat, ticket, text):
        submit(ws, chat, ticket, text)
        run = frame(ws, "start", ticket_id=ticket)["run_id"]
        reply = frame(ws, "done", run_id=run, durable=True, status="ok")
        assert reply["text"] == "Answer from test-A"
        frame(ws, "run:settled", run_id=run)
        transcript.extend([("user", text), ("assistant", reply["text"])])

    with open_profile(root, "adapter", monkeypatch) as (ws, session):
        chat = session["id"]
        send_once(ws, chat, "first", "kept on both")
    transfer(root, copy)
    original = snapshot(root)
    rehearsal = check(root, copy=copy, upgrade=True)
    assert rehearsal["host_locks_verified"] and "conversations" in rehearsal["verified_upgrades"]
    assert rehearsal["stores"]["conversations"]["turns"] > 0
    with open_profile(copy, "native", monkeypatch) as (ws, migrated):
        assert migrated["id"] == chat
        assert [(m["role"], m["text"]) for m in migrated["messages"]] == transcript
        assert check(root, copy=copy, stable=False, blocked=True)["reason"] == "copy_unavailable"
        assert check(root, history=copy, stable=False, blocked=True)["reason"] == "history_unavailable"
        review(ws, chat, 1)
        assert len(provider.calls) == 1
        send_once(ws, chat, "second", "saved on the trial copy Ω")
    assert snapshot(root) == original
    assert check(root, copy=copy, blocked=True)["reason"] == "copy_unverified"
    assert check(root, copy=copy, upgrade=True, blocked=True)["reason"] == "copy_unverified"
    compared = check(root, history=copy, upgrade=True)
    assert "verified_copy" not in compared
    assert compared["verified_history"]["extended_branches"] == 1
    assert compared["verified_history"]["branches"] == 1
    assert compared["verified_history"]["turns"] == rehearsal["stores"]["conversations"]["turns"]
    assert compared["trial_additions"]["live_branches"] == 0
    assert compared["trial_additions"]["turns"] == compared["trial_additions"]["run_settlements"] == 1
    assert check(copy, history=root, blocked=True)["reason"] == "history_unverified"
    assert "astb" in check(copy, upgrade=True)["verified_upgrades"]
    with open_profile(copy, "adapter", monkeypatch) as (ws, reopened):
        assert reopened["id"] == chat
        assert [(m["role"], m["text"]) for m in reopened["messages"]] == transcript
        submit(ws, chat, "second", "conflicting admission")
        assert frame(ws, "chat:rejected", ticket_id="second")["error"] == "submission_ticket_conflict"
    assert check(root, history=copy)["verified_history"] == compared["verified_history"]
    assert snapshot(root) == original
    assert len(provider.calls) == 2

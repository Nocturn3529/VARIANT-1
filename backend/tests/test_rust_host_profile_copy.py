"""Verify a separate pre-switch copy without opening either profile for recovery."""

import os
import shutil

import pytest

from tests.test_rust_host import BINARY, frame, provider, submit
from tests.test_rust_host_profile_check import check, snapshot
from tests.test_rust_host_profile_handoff import open_profile, review

pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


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
    shutil.copytree(root, copy)
    original = snapshot(root)
    assert check(root, copy=copy)["host_locks_verified"]
    with open_profile(copy, "native", monkeypatch) as (ws, migrated):
        assert migrated["id"] == chat
        assert [(m["role"], m["text"]) for m in migrated["messages"]] == transcript
        assert check(root, copy=copy, stable=False, blocked=True)["reason"] == "copy_unavailable"
        review(ws, chat, 1)
        assert len(provider.calls) == 1
        send_once(ws, chat, "second", "saved on the trial copy Ω")
    assert snapshot(root) == original
    assert check(root, copy=copy, blocked=True)["reason"] == "copy_unverified"
    with open_profile(copy, "adapter", monkeypatch) as (ws, reopened):
        assert reopened["id"] == chat
        assert [(m["role"], m["text"]) for m in reopened["messages"]] == transcript
        submit(ws, chat, "second", "conflicting admission")
        assert frame(ws, "chat:rejected", ticket_id="second")["error"] == "submission_ticket_conflict"
    assert snapshot(root) == original
    assert len(provider.calls) == 2

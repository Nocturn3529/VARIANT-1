"""Stopped profiles can prove bytes and record retention without repairing either copy."""

from contextlib import closing
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess

import pytest

from artifacts import ContentAddressedArtifactStore
from chat_sessions import build_chat_sessions
from tests.test_rust_host import BINARY
from tests.test_rust_host_profile_check import check, snapshot

pytestmark = pytest.mark.skipif(not BINARY, reason="requires a native Rust host")
ROOT = Path("data/astb/artifacts")
INDEX = ROOT / "artifact-grants.sqlite3"
DATA = b"private-sentinel" * 9000


def conversation(profile):
    sessions = build_chat_sessions(data_dir=str(profile / "data"))
    chat = sessions.create_session("Synthetic conversation")
    sessions.append_messages(chat, [{"role": "user", "text": "example"}, {"role": "assistant", "text": "saved"}])
    return chat


def add(profile, chat):
    store = ContentAddressedArtifactStore(str(profile / ROOT))
    for kind in ("attachment", "cell_result"):
        item = store.put_bytes(DATA, scope="chat:" + chat, kind=kind, media_type="text/plain")
    return item.sha256


@pytest.fixture
def profiles(tmp_path):
    original = tmp_path / "original Ω"
    trial = tmp_path / "trial"
    chat = conversation(original)
    digest = add(original, chat)
    with closing(sqlite3.connect(original / INDEX)) as conn, conn:
        conn.execute("CREATE TABLE artifact_retired_scope(scope TEXT PRIMARY KEY, retired_at REAL NOT NULL) WITHOUT ROWID")
        conn.execute("INSERT INTO artifact_retired_scope VALUES('private-sentinel',123)")
    shutil.copytree(original, trial)
    return original, trial, digest


def test_extra_objects_scopes_and_mixed_uses_are_counted_without_paths(profiles):
    original, trial, digest = profiles
    report = check(original, artifacts=True, copy=trial)
    assert report["artifact_integrity"] == {"status": "verified", "objects": 1, "bytes": len(DATA)}
    assert "verified_artifacts" not in report and "verified_upgrades" not in report
    store = ContentAddressedArtifactStore(str(trial / ROOT))
    store.put_bytes(b"", scope="chat:other", kind="attachment")
    store.put_bytes(DATA, scope="chat:other", kind="attachment")
    report = check(original, history=trial, upgrade=True, artifacts=True)
    assert report["trial_profile"]["artifact_integrity"] == {"status": "verified", "objects": 2, "bytes": len(DATA)}
    assert report["verified_artifacts"] == {
        "status": "retained",
        "retained": {"objects": 1, "grants": 1, "semantic_grants": 2, "retired_scopes": 1},
        "added": {"objects": 1, "grants": 2, "semantic_grants": 2, "retired_scopes": 0},
    }
    assert digest not in json.dumps(report) and "chat:other" not in json.dumps(report)


@pytest.mark.parametrize("damage", ["same_size", "size", "missing", "hardlink", "symlink", "shard"])
def test_history_without_content_check_cannot_prove_bytes(profiles, damage):
    original, trial, digest = profiles
    blob = trial / ROOT / digest[:2] / digest[2:4] / digest
    if damage == "same_size":
        blob.write_bytes(DATA[:-1] + b"?")
    elif damage == "size":
        blob.write_bytes(DATA + b"?")
    elif damage == "missing":
        blob.unlink()
    elif damage == "hardlink":
        os.link(blob, trial.parent / "outside")
    else:
        if os.name == "nt":
            pytest.skip("creating Windows symlinks may require elevation")
        path = blob if damage == "symlink" else blob.parent
        outside = path.rename(trial.parent / "outside")
        path.symlink_to(outside, target_is_directory=damage == "shard")
    normal = check(original, history=trial, upgrade=True)
    assert "artifact_integrity" not in normal and "verified_artifacts" not in normal
    assert check(trial, blocked=True, artifacts=True)["reason"] == "artifact_content_unverified"
    blocked = check(original, history=trial, artifacts=True, blocked=True)
    assert blocked["reason"] == "trial_artifacts_unverified"


@pytest.mark.parametrize("change", [
    "DELETE FROM artifact_semantic_grant WHERE kind='attachment'",
    "DELETE FROM artifact_grant",
    "DELETE FROM artifact_retired_scope",
    "UPDATE artifact_object SET created_at=0",
    "UPDATE artifact_grant SET scope='private-sentinel-2'",
    "DROP TABLE artifact_object",
    None,
])
def test_history_requires_actual_saved_rows_even_if_upgrade_can_recreate_them(profiles, change):
    original, trial, _ = profiles
    if change:
        with closing(sqlite3.connect(trial / INDEX)) as conn, conn:
            conn.execute(change)
    else:
        (trial / INDEX).unlink()
    check(original, history=trial, upgrade=True)
    blocked = check(original, history=trial, artifacts=True, upgrade=True, blocked=True)
    assert blocked["reason"] == "artifact_history_unverified"


def test_legacy_grant_only_index_and_missing_original_are_distinguished(tmp_path):
    original, trial = tmp_path / "old", tmp_path / "new"
    chat = conversation(original)
    shutil.copytree(original, trial)
    add(trial, chat)
    report = check(original, history=trial, artifacts=True)
    assert report["verified_artifacts"] == {"status": "no_original_index"}
    assert report["artifact_integrity"] == {"status": "no_index"}
    assert report["trial_profile"]["artifact_integrity"]["objects"] == 1
    shutil.copytree(trial / ROOT, original / ROOT)
    with closing(sqlite3.connect(original / INDEX)) as conn, conn:
        conn.executescript("DROP TABLE artifact_object; DROP TABLE artifact_semantic_grant;")
    report = check(original, history=trial, artifacts=True)
    assert report["stores"]["artifacts"]["objects"] == 0
    assert report["artifact_integrity"]["bytes"] == len(DATA)
    assert report["verified_artifacts"]["retained"]["grants"] == 1
    assert report["verified_artifacts"]["added"]["objects"] == 1


def test_untrusted_digest_and_duplicate_flag_are_refused(profiles):
    original, _, _ = profiles
    with closing(sqlite3.connect(original / INDEX)) as conn, conn:
        conn.execute("DELETE FROM artifact_grant")
        conn.execute("DELETE FROM artifact_semantic_grant")
        conn.execute("UPDATE artifact_object SET sha256='../private-sentinel',ref='artifact://sha256/../private-sentinel'")
    assert check(original, artifacts=True, blocked=True)["reason"] == "artifact_content_unverified"
    before = snapshot(original)
    run = subprocess.run(
        [BINARY, "--check-profile", original, "--verify-artifacts", "--verify-artifacts"],
        env={"PATH": os.environ["PATH"], "HOME": str(original.parent), "USERPROFILE": str(original.parent)},
        cwd=original.parent, capture_output=True, timeout=15,
    )
    assert run.returncode == 2 and not run.stderr and not run.stdout
    assert before == snapshot(original)

"""Offline checks inspect only a named, stopped profile and never migrate it."""

import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess

import pytest

from tests.test_rust_host import BINARY, provider
from tests.test_rust_host_profile_handoff import open_profile


pytestmark = pytest.mark.skipif(not BINARY, reason="requires the Rust host executable")


def snapshot(profile):
    return {
        str(p.relative_to(profile)): (
            p.lstat().st_mtime_ns,
            hashlib.sha256(p.read_bytes()).hexdigest() if not p.is_symlink() and p.is_file() else None,
        )
        for p in profile.rglob("*")
    }


def check(profile, *, blocked=False, stable=True, verify=None, copy=None):
    before = snapshot(profile) if stable else None
    copied = snapshot(copy) if stable and copy is not None else None
    args = [BINARY, "--check-profile", str(profile)]
    if verify is not None:
        args.extend(["--verify-model-key", str(verify)])
    if copy is not None:
        args.extend(["--verify-copy", str(copy)])
    run = subprocess.run(
        args, cwd=profile.parent,
        capture_output=True, timeout=15, text=True,
        env={"HOME": str(profile.parent), "USERPROFILE": str(profile.parent), "PATH": os.environ["PATH"]},
    )
    if stable:
        assert snapshot(profile) == before
        if copy is not None:
            assert snapshot(copy) == copied
    assert run.stderr == ""
    assert run.returncode == int(blocked), run.stdout
    assert str(profile) not in run.stdout and "private-sentinel" not in run.stdout
    report = json.loads(run.stdout)
    assert report["schema"] == "variant1.profile-check.v1"
    if blocked:
        assert report["status"] == "blocked"
        assert set(report) == {"schema", "status", "reason"}
    else:
        assert report["status"] in {"ok", "review"}
    return report


def test_check_between_python_and_native(tmp_path, provider, monkeypatch):
    for mode in ("adapter", "native", "adapter"):
        with open_profile(tmp_path, mode, monkeypatch) as (_, session):
            assert session["id"]
            assert check(tmp_path, blocked=True, stable=False)["reason"] == "profile_busy_or_unsafe"
        report = check(tmp_path)
        assert report["host_locks_verified"]
        assert report["stores"]["conversations"]["conversations"] == 1
        assert report["stores"]["astb"]["version"] <= 6
        assert report["stores"]["work"]["version"] <= 6
    assert not provider.calls


@pytest.mark.parametrize("args", [
    [], ["relative"], ["/unused", "extra"], ["/unused", "--verify-copy"],
    ["/unused", "--verify-copy", "relative"],
    ["/unused", "--verify-copy", "/a", "--verify-copy", "/b"],
])
def test_explicit_profile_only(tmp_path, args):
    result = subprocess.run([BINARY, "--check-profile", *args], cwd=tmp_path,
                            capture_output=True, timeout=5)
    assert result.returncode == 2
    assert not result.stdout and not result.stderr
    assert not list(tmp_path.iterdir())


def test_config_only_offline_profile_never_opens_credentials(tmp_path):
    root = tmp_path / "private-sentinel Ω"
    assert check(root, blocked=True)["reason"] == "profile_unavailable"
    root.mkdir()
    assert check(root, blocked=True)["reason"] == "unrecognized_profile"
    config = root / "config"
    config.mkdir()
    settings = config / "llm_config.json"
    for body in ("not json", "[]", '{"cloud":{"keys":"private-sentinel"}}'):
        settings.write_text(body)
        assert check(root, blocked=True)["reason"] == "configuration_unavailable"
    settings.write_text(json.dumps({"cloud": {"keys": {"provider": "private-sentinel"}}}))
    (root / "private").mkdir()
    (root / "private" / "secretstore.key").write_text("invalid-private-sentinel")
    (root / "backend.json").write_text('{"token":"private-sentinel"}')
    result = check(root)
    assert result == {
        "schema": "variant1.profile-check.v1", "status": "review", "host_locks_verified": False,
        "warnings": ["legacy_ownership_unverified", "connection_record_present", "review_credential_access"],
        "model_settings": True, "saved_model_accounts": True, "stores": {},
    }


def test_explicit_model_key_verifies_legacy_pool_and_oauth_offline(tmp_path, monkeypatch):
    from security import secretstore

    profile = tmp_path / "copy"
    config = profile / "config"
    config.mkdir(parents=True)
    settings = config / "llm_config.json"
    key = tmp_path / "private-sentinel.key"
    monkeypatch.setenv("VARIANT1_SECRETSTORE_KEY", str(key))
    monkeypatch.delenv("VARIANT1_SECRETSTORE_DISABLED", raising=False)
    tokens = [secretstore.encrypt("private-sentinel-" + str(i)) for i in range(5)]
    cloud = {
        "keys": {"test": tokens[0]},
        "credential_pools": {"pool": [{"secret": tokens[1]}, {"secret": tokens[2]}]},
        "oauth": {"test": {"access_token": tokens[3], "refresh_token": tokens[4]}},
    }
    settings.write_text(json.dumps({"cloud": cloud}))
    selector = "current-user" if os.name == "nt" else key
    before = snapshot(tmp_path)
    assert "model_key_check" not in check(profile)
    report = check(profile, verify=selector)
    assert report["model_key_check"] == "verified"
    assert report["status"] == "review" and "review_credential_access" in report["warnings"]
    assert all(t not in json.dumps(report) for t in tokens)
    assert snapshot(tmp_path) == before
    assert not (profile / "private").exists()
    if os.name != "nt":
        other = tmp_path / "private-sentinel-other.key"
        monkeypatch.setenv("VARIANT1_SECRETSTORE_KEY", str(other))
        secretstore.encrypt("other-test-only")
        assert check(profile, verify=other, blocked=True)["reason"] == "model_key_unavailable"
        other.unlink()
        assert check(profile, verify=other, blocked=True)["reason"] == "model_key_unavailable"
        assert not other.exists()
        other.symlink_to(key)
        assert check(profile, verify=other, blocked=True)["reason"] == "model_key_unavailable"
    for slot, field in [(cloud["keys"], "test"), (cloud["credential_pools"]["pool"][1], "secret"),
                        (cloud["oauth"]["test"], "access_token"), (cloud["oauth"]["test"], "refresh_token")]:
        old = slot[field]
        slot[field] = "broken-private-sentinel"
        settings.write_text(json.dumps({"cloud": cloud}))
        assert check(profile, verify=selector, blocked=True)["reason"] == "model_key_unavailable"
        slot[field] = old
    settings.write_text("{}")
    assert check(profile, verify=selector)["model_key_check"] == "no_saved_tokens"


@pytest.mark.parametrize("case", ["symlink", "hardlink", "directory"])
def test_redirected_profile_files_refused(tmp_path, case):
    root = tmp_path / "profile"
    root.mkdir()
    target = tmp_path / "foreign"
    target.mkdir()
    original = target / "llm_config.json"
    original.write_text("{}")
    dest = root / "config"
    if case == "directory":
        dest.symlink_to(target, target_is_directory=True)
    else:
        dest.mkdir()
        path = dest / original.name
        if case == "hardlink":
            path.hardlink_to(original)
        else:
            path.symlink_to(original)
    before = snapshot(target)
    assert check(root, blocked=True)["reason"] == "configuration_unavailable"
    assert snapshot(target) == before


def database(root, scope="astb", name="astb"):
    path = root / "data" / scope / (name + ".sqlite3")
    path.parent.mkdir(exist_ok=True, parents=True)
    return path


def populate(path, sql):
    db = sqlite3.connect(path)
    try:
        db.executescript(sql)
        db.commit()
    finally:
        db.close()


def test_pending_and_uncertain_evidence_not_replayed(tmp_path):
    profile = tmp_path / ("Ω # private-sentinel" if os.name == "nt" else "Ω #? private-sentinel")
    populate(database(profile), """
        CREATE TABLE schema_migration(version INTEGER);
        INSERT INTO schema_migration VALUES (6);
        CREATE TABLE astb_chat_runtime(chat_id TEXT);
        CREATE TABLE astb_input_ticket(state TEXT);
        INSERT INTO astb_input_ticket VALUES ('preparing'),('completed');
        CREATE TABLE astb_outer_tool_call(state TEXT);
        INSERT INTO astb_outer_tool_call VALUES ('dispatched'),('succeeded'),('unknown_effect');
        CREATE TABLE native_reply_checkpoint(payload TEXT);
        INSERT INTO native_reply_checkpoint VALUES ('private-sentinel');
    """)
    populate(database(profile, name="kernel-cells"), """
        CREATE TABLE kernel_cell_ledger(execution_id TEXT PRIMARY KEY, status TEXT);
        INSERT INTO kernel_cell_ledger VALUES ('private-sentinel','unknown_effect');
        CREATE TABLE kernel_cell_admission(execution_id TEXT PRIMARY KEY);
        INSERT INTO kernel_cell_admission VALUES ('private-sentinel'),('pending');
    """)
    populate(database(profile, "work", "work"), """
        CREATE TABLE work_schema_migration(version INTEGER);
        INSERT INTO work_schema_migration VALUES (5),(6);
        CREATE TABLE work_job(status TEXT);
        INSERT INTO work_job VALUES ('leased'),('waiting'),('queued'),('cancelled'),('unknown_effect');
    """)
    report = check(profile)
    assert report["status"] == "review"
    assert set(report["warnings"]) == {
        "legacy_ownership_unverified", "unfinished_work", "uncertain_effects", "pending_reply",
    }
    assert report["stores"]["astb"] == {
        "version": 6, "pending_replies": 1, "unfinished": 1, "unknown_effects": 2, "runtimes": 0,
    }
    assert report["stores"]["work"] == {"version": 6, "jobs": 5, "unfinished": 3, "unknown_effects": 1}
    assert report["stores"]["cells"] == {"recorded": 1, "unfinished": 1, "unknown_effects": 1}


@pytest.mark.parametrize("mixed", [False, True])
def test_pending_receipt_requires_exact_charge_identity(tmp_path, mixed):
    store = database(tmp_path)
    populate(store, """
        CREATE TABLE schema_migration(version INTEGER);
        INSERT INTO schema_migration VALUES (6);
        CREATE TABLE astb_chat_runtime(chat_id TEXT);
        CREATE TABLE astb_input_ticket(state TEXT);
        CREATE TABLE astb_outer_tool_call(state TEXT);
        CREATE TABLE native_reply_checkpoint(chat_id TEXT, run_id TEXT, admission_id TEXT);
        CREATE TABLE astb_run_settlement(chat_id TEXT, run_id TEXT, admission_id TEXT);
        INSERT INTO native_reply_checkpoint VALUES ('a','private-sentinel','first');
        INSERT INTO astb_run_settlement VALUES ('a','private-sentinel','first'),
            ('b','another','other'),('a','another','second'),('b','private-sentinel','second');
    """)
    if mixed:
        populate(store, "INSERT INTO native_reply_checkpoint VALUES ('b','another','second')")
    report = check(tmp_path)
    assert report["status"] == "review"
    assert report["stores"]["astb"]["pending_replies"] == 1 + int(mixed)
    assert report["stores"]["astb"]["pending_receipt_confirmations"] == 1
    assert "pending_receipt_confirmation" in report["warnings"]
    assert ("pending_reply" in report["warnings"]) is mixed


@pytest.mark.parametrize("case", ["newer", "view", "empty", "damaged", "wal", "journal", "orphan"])
def test_unsupported_or_dirty_database_stops_inspection(tmp_path, case):
    path = database(tmp_path, "work", "work")
    if case == "orphan":
        Path(str(path) + "-shm").touch()
    elif case in ("empty", "damaged"):
        path.write_bytes(b"" if case == "empty" else b"private-sentinel")
    else:
        populate(path, """
            CREATE TABLE work_schema_migration(version INTEGER);
            INSERT INTO work_schema_migration VALUES (5);
        """ + ("CREATE VIEW work_job AS SELECT 'running' AS status;" if case == "view"
               else "CREATE TABLE work_job(status TEXT);"))
        if case == "newer":
            populate(path, "INSERT INTO work_schema_migration VALUES (9999);")
        if case in ("wal", "journal"):
            Path(str(path) + "-" + case).write_bytes(b"private-sentinel")
    reason = "pending_sqlite_journal" if case in ("wal", "journal") else "check_work_store"
    assert check(tmp_path, blocked=True)["reason"] == reason

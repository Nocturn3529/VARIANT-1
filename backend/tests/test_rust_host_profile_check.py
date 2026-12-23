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
    rows = {}
    for path in profile.rglob("*"):
        info = path.lstat()
        digest = None
        if not path.is_symlink() and path.is_file():
            # Windows can lock byte zero even on an empty ownership file.
            data = b"" if info.st_size == 0 else path.read_bytes()
            digest = hashlib.sha256(data).hexdigest()
        rows[str(path.relative_to(profile))] = (info.st_mtime_ns, digest)
    return rows


def check(profile, *, blocked=False, stable=True, verify=None, copy=None, upgrade=False, history=None, artifacts=False):
    before = snapshot(profile) if stable else None
    target = copy if copy is not None else history
    copied = snapshot(target) if stable and target is not None else None
    args = [BINARY, "--check-profile", str(profile)]
    if upgrade:
        args.append("--verify-upgrade")
    if artifacts:
        args.append("--verify-artifacts")
    if verify is not None:
        args.extend(["--verify-model-key", str(verify)])
    if copy is not None:
        args.extend(["--verify-copy", str(copy)])
    if history is not None:
        args.extend(["--verify-history", str(history)])
    run = subprocess.run(
        args, cwd=profile.parent,
        capture_output=True, timeout=15, text=True,
        env={"HOME": str(profile.parent), "USERPROFILE": str(profile.parent), "PATH": os.environ["PATH"]},
    )
    if stable:
        assert snapshot(profile) == before
        if target is not None:
            assert snapshot(target) == copied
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
        rehearsal = check(tmp_path, upgrade=True)
        assert set(rehearsal.pop("verified_upgrades")) == set(report["stores"])
        assert rehearsal == report
    assert not provider.calls


@pytest.mark.parametrize("args", [
    [], ["relative"], ["/unused", "extra"], ["/unused", "--verify-copy"],
    ["/unused", "--verify-copy", "relative"],
    ["/unused", "--verify-copy", "/a", "--verify-copy", "/b"],
    ["/unused", "--verify-upgrade", "--verify-upgrade"],
    ["/unused", "--verify-upgrade", "extra"],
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


@pytest.mark.parametrize("field", ["model", "mmproj"])
def test_check_warns_of_fixed_model_paths_and_external_servers_without_opening_them(tmp_path, field):
    config = tmp_path / "config"
    config.mkdir()
    outside = tmp_path.parent / "private-sentinel.gguf"
    local = {field: str(outside), "autostart": False}
    model = config / "llm_config.json"
    model.write_text(json.dumps({"local": local}))
    warnings = check(tmp_path)["warnings"]
    assert {"review_local_server", "absolute_local_model_path"} <= set(warnings)
    assert not outside.exists()
    model.write_text(json.dumps({"local": {field: "models/user/file.gguf"}, "inference": {"runtime": "mlx"}}))
    warnings = check(tmp_path)["warnings"]
    assert "review_local_server" in warnings and "absolute_local_model_path" not in warnings
    model.write_text('{"local":{"autostart":true},"inference":{"runtime":"llamacpp"}}')
    assert "review_local_server" not in check(tmp_path)["warnings"]


def test_stopped_profile_warns_before_enabled_tasks_or_services_can_start(tmp_path):
    root = tmp_path / "private-sentinel"
    config = root / "config"
    config.mkdir(parents=True)
    data = root / "data"
    data.mkdir()
    for name in (".host-lifecycle.lock", ".host-writer.lock"):
        lock = data / name
        lock.write_bytes(b"")
        lock.chmod(0o600)
    model = config / "llm_config.json"
    model.write_text("{}")
    automation = config / "automations.json"
    paused = {"id": "private-sentinel", "enabled": False, "prompt": "private-sentinel"}
    automation.write_text(json.dumps({"tasks": [paused]}))
    search = config / "tools.json"
    options = {"managed": True, "autostart": True}
    search.write_text(json.dumps({"web_search": {"provider": "variant1", "searxng": options}}))
    assert check(root)["status"] == "ok"
    enabled = {"id": "second", "enabled": True, "prompt": "private-sentinel"}
    automation.write_text(json.dumps({"tasks": [paused, enabled]}))
    result = check(root)
    assert result["status"] == "review" and result["warnings"] == ["enabled_automations"]
    assert result["enabled_automations"] == 1
    model.write_text(json.dumps({"local": {"prewarm": True, "model": "private-sentinel"}}))
    search.write_text(json.dumps({"web_search": {"provider": "searxng", "searxng": options}}))
    (config / "messaging.json").write_text(json.dumps({"enabled": True, "token": "private-sentinel"}))
    assert set(check(root)["warnings"]) == {
        "enabled_automations", "local_model_prewarm", "managed_search_autostart", "messaging_enabled",
    }
    options["managed"] = False
    search.write_text(json.dumps({"web_search": {"provider": "searxng", "searxng": options}}))
    assert "managed_search_autostart" not in check(root)["warnings"]


@pytest.mark.parametrize("tasks", [
    {}, {"tasks": [{}]}, {"version": 2, "tasks": []},
    {"tasks": [{"id": "private-sentinel"}, {"id": "private-sentinel"}]},
    {"tasks": [{"id": "only", "scheduled_claim": "private-sentinel"}]},
])
def test_stopped_profile_rejects_unreadable_schedules_before_copy(tmp_path, tasks):
    config = tmp_path / "config"
    config.mkdir()
    (config / "llm_config.json").write_text("{}")
    (config / "automations.json").write_text(json.dumps(tasks))
    assert check(tmp_path, blocked=True)["reason"] == "automation_settings_unavailable"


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


@pytest.mark.parametrize("upgrade", [False, True])
def test_kernel_scratch_check_is_passive_and_requires_a_directory(tmp_path, upgrade):
    root = tmp_path / "profile"
    (root / "config").mkdir(parents=True)
    (root / "config" / "llm_config.json").write_text("{}")
    scratch = root / "data" / "astb" / "kernels"
    scratch.parent.mkdir(parents=True)
    assert check(root, upgrade=upgrade)["status"] == "review"
    assert not scratch.exists()
    scratch.mkdir()
    assert check(root, upgrade=upgrade)["status"] == "review"
    scratch.rmdir()
    scratch.write_text("private-sentinel")
    assert check(root, upgrade=upgrade, blocked=True)["reason"] == "profile_busy_or_unsafe"


@pytest.mark.parametrize("upgrade", [False, True])
def test_kernel_scratch_check_refuses_a_redirected_directory(tmp_path, upgrade):
    root = tmp_path / "profile"
    (root / "config").mkdir(parents=True)
    (root / "config" / "llm_config.json").write_text("{}")
    scratch = root / "data" / "astb" / "kernels"
    scratch.parent.mkdir(parents=True)
    outside = tmp_path / "foreign"
    outside.mkdir()
    (outside / "private-sentinel").write_text("unchanged")
    before = snapshot(outside)
    scratch.symlink_to(outside, target_is_directory=True)
    assert check(root, upgrade=upgrade, blocked=True)["reason"] == "profile_busy_or_unsafe"
    assert snapshot(outside) == before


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


@pytest.mark.parametrize(("scope", "name", "problem", "reason"), [
    ("conversations", "conversations", "DROP TABLE conversation_edge", "conversation_upgrade_failed"),
    ("astb", "astb", "ALTER TABLE astb_input_ticket ADD COLUMN extra TEXT", "session_upgrade_failed"),
    ("work", "work", "ALTER TABLE work_job RENAME COLUMN scope_json TO other", "work_upgrade_failed"),
    ("astb", "kernel-cells", "DROP INDEX kernel_admission_origin; "
     "ALTER TABLE kernel_cell_admission RENAME COLUMN payload_json TO other", "cell_upgrade_failed"),
])
def test_trial_catches_migrations_that_record_counts_cannot(tmp_path, provider, monkeypatch,
                                                           scope, name, problem, reason):
    with open_profile(tmp_path, "native", monkeypatch):
        pass
    populate(database(tmp_path, scope, name), problem)
    report = check(tmp_path)
    assert "verified_upgrades" not in report
    assert set(report["stores"]) == {
        "conversations", "work", "astb", "cells", "tools", "execution", "coding", "catalog", "context", "extensions",
        "artifacts", "mcp_requests",
    }
    assert report["stores"]["mcp_requests"] == {"calls": 0, "unknown_effects": 0, "retired_chats": 0}
    assert report["stores"]["artifacts"] == {"objects": 0, "grants": 0, "semantic_grants": 0, "retired_scopes": 0}
    assert check(tmp_path, upgrade=True, blocked=True)["reason"] == reason
    assert not provider.calls


def test_trial_backfills_only_the_disposable_work_store(tmp_path, provider, monkeypatch):
    with open_profile(tmp_path, "native", monkeypatch):
        pass
    db = database(tmp_path, "work", "work")
    populate(db, """
        INSERT INTO work_job(job_id,owner_kind,owner_id,kind,status,scope_json,
                             request_fingerprint,available_at,created_at,updated_at)
        VALUES('private-sentinel','user','fixture','fixture','queued','{}','',1,1,1);
    """)
    report = check(tmp_path, upgrade=True)
    assert "work" in report["verified_upgrades"] and "unfinished_work" in report["warnings"]
    populate(db, """
        CREATE TRIGGER alter_request AFTER UPDATE OF request_fingerprint ON work_job
        BEGIN
            UPDATE work_job SET status='succeeded' WHERE job_id=NEW.job_id;
        END;
    """)
    assert check(tmp_path, blocked=True, upgrade=True)["reason"] == "work_upgrade_failed"
    assert check(tmp_path)["stores"]["work"]["unfinished"] == report["stores"]["work"]["unfinished"]
    assert not provider.calls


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


def test_child_accounting_distinguishes_measured_from_unconfirmed_usage(tmp_path):
    store = database(tmp_path)
    populate(store, """
        CREATE TABLE schema_migration(version INTEGER);
        INSERT INTO schema_migration VALUES (6);
        CREATE TABLE astb_chat_runtime(chat_id TEXT);
        CREATE TABLE astb_input_ticket(state TEXT);
        CREATE TABLE astb_outer_tool_call(state TEXT);
        CREATE TABLE native_child_budget(state TEXT, usage_json TEXT);
        INSERT INTO native_child_budget VALUES ('running',''),('measured','private-sentinel'),
            ('measured','private-sentinel'),('charged','private-sentinel'),('unknown','');
    """)
    result = check(tmp_path)
    assert result["stores"]["astb"]["pending_child_charges"] == 2
    assert result["stores"]["astb"]["unconfirmed_child_usage"] == 1
    assert "pending_child_charges" in result["warnings"] and "unconfirmed_child_usage" in result["warnings"]
    populate(store, "DELETE FROM native_child_budget WHERE state IN ('measured','running')")
    done = check(tmp_path)
    for name in ("pending_child_charges", "unconfirmed_child_usage"):
        assert done["stores"]["astb"][name] == 0 and name not in done["warnings"]
    assert done["stores"]["astb"]["unknown_child_usage"] == 1 and "unknown_child_usage" in done["warnings"]
    populate(store, "UPDATE native_child_budget SET state='future' WHERE state='unknown'")
    assert check(tmp_path, blocked=True)["reason"] == "check_session_store"
    populate(store, "DROP TABLE native_child_budget; CREATE VIEW native_child_budget AS SELECT 'running' AS state")
    assert check(tmp_path, blocked=True)["reason"] == "check_session_store"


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

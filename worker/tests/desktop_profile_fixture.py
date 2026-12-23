"""Build stopped synthetic profiles for the desktop smoke driver, without a service."""

from contextlib import closing
from hashlib import sha256
import json
from pathlib import Path
import shutil
import sqlite3
import time

from tests.artifact_fixture import ContentAddressedArtifactStore
from tests.conversation_fixture import open_sessions


HOST = Path(__file__).resolve().parents[2] / "rust/host/src"


def comparison(home, *, verify_artifacts):
    original, trial = home / "Original", home / "Trial 東京"
    assert home.name.startswith("variant1-e2e-") and not original.exists() and not trial.exists()
    sessions = open_sessions(original / "data/conversations")
    chat = sessions.create_session("Sample chat")
    sessions.append_messages(chat, [{"role": "user", "text": "First note"}, {"role": "assistant", "text": "Saved note"}])
    shutil.copytree(original, trial)
    copy = open_sessions(trial / "data/conversations")
    copy.append_messages(chat, [{"role": "user", "text": "Extra note"},
                                {"role": "assistant", "text": "Saved an extra note"}])
    if verify_artifacts:
        add_transfer_records(original, trial, chat)


def add_transfer_records(original, trial, chat):
    root = "data/astb/artifacts"
    scope = "chat:" + chat
    source = ContentAddressedArtifactStore(original / root)
    source.put_bytes(b"Fixture file\n", scope=scope, kind="attachment", media_type="text/plain")
    shutil.copytree(original / root, trial / root)
    copied = ContentAddressedArtifactStore(trial / root)
    copied.put_bytes(b"", scope=scope, kind="attachment", media_type="text/plain")

    # A saved result was released and leased for a second attempt. That lease expired
    # before a handler started. The comparison should recover exactly one continuation.
    plan = {
        "task": {"id": "offline", "model_route": {"mode": "cloud", "provider": "fixture", "model": "inert"}},
        "checkpoint_scope": "job", "trigger_source": "manual",
        "claim_id": "", "claim_kind": "", "payload": "", "cancellation_epoch": 0,
    }
    at = time.time() - 3600
    scope = dict.fromkeys(("chat_id", "conversation_id", "branch_id", "workspace_id", "goal_id",
                           "goal_run_id", "step_id", "worktree_id", "catalog_release_id"), "")
    scope.update(workspace_revision=0, attempt=0, kernel_generation=0)
    path = trial / "data/work/work.sqlite3"
    path.parent.mkdir()
    with closing(sqlite3.connect(path)) as db, db:
        db.executescript((HOST / "workspace/schema.sql").read_text(encoding="utf-8"))
        db.execute("INSERT INTO work_schema_migration VALUES(5,?,'fixture')", (at,))
        db.execute("""
            INSERT INTO work_job(job_id,owner_kind,owner_id,kind,status,scope_json,revision,input_manifest_json,
                                 lease_owner,lease_epoch,lease_expires_at,attempt,max_attempts,progress_json,
                                 idempotency_key,request_fingerprint,available_at,created_at,updated_at)
            VALUES('offline-1','automation','offline','automation.execute.v1','leased',?,6,?,
                   'comparison',2,?,2,3,'{"automation_finished":"skipped"}',
                   'automation:offline:manual:sample','fixture',?,?,?)
        """, (json.dumps(scope), json.dumps(plan), at + 30, at + 5, at, at + 6))
        events = ("created", "leased", "started", "progress", "released", "leased")
        for revision, event in enumerate(events, 1):
            db.execute("""
                INSERT INTO work_event(event_id,aggregate_kind,aggregate_id,aggregate_version,event_type,
                                       scope_json,actor_kind,actor_id,request_fingerprint,created_at)
                VALUES(?,'job','offline-1',?,?,?,'worker','comparison','fixture',?)
            """, (f"event-{revision}", revision, "job." + event, json.dumps(scope), at + revision))
        # Each committed event has a pending delivery until a dispatcher runs.
        db.execute("""
            INSERT INTO work_outbox(outbox_id,event_id,event_sequence,available_at,created_at)
            SELECT 'out-' || sequence,event_id,sequence,created_at,created_at FROM work_event
        """)
        db.execute("UPDATE work_job SET event_cursor=? WHERE job_id='offline-1'", (len(events),))


# Stable v6 slot positions, including capabilities that are deliberately absent for workers.
SLOTS = {
    "build": ("read_file", "glob", "grep", "apply_patch", "run_command", "artifacts", "", ""),
    "explore": ("web_search", "browser", "computer", ""),
    "operate": ("ask_user", "children", "skills", "connectors", "peers", ""),
    "base": ("toolbelt", "session"),
}


def _catalog_document(bindings):
    rows = {item["binding"]["alias"]: item for item in bindings}
    categories = []
    for name, aliases in SLOTS.items():
        base = name == "base"
        slots, apis = [], []
        for index, alias in enumerate(aliases, 1):
            direct = alias in ("read_file", "glob", "grep", "apply_patch", "run_command", "web_search", "ask_user")
            projection = "python_api" if base else "seeds" if direct else "object"
            namespace = "tools" if direct else alias
            item = rows.get(alias)
            methods = []
            if item:
                assert item["category_id"] == name
                binding = dict(item["binding"], alias=alias, tool_name=alias, bundle=alias, condition="",
                               projection=projection, namespace=namespace)
                methods = [dict(method, condition="") for method in item["methods"]]
            if base:
                assert item
                apis.append(dict(name=alias, tool_name=alias, status="available", transport=binding, methods=methods))
            else:
                slots.append(dict(position=index, baseline_version=0, bundle=alias, projection=projection,
                                  status="seed" if item else "unavailable" if alias else "vacant",
                                  primary_alias=alias if item else None, primary_namespace=namespace if item else None,
                                  bindings=[binding] if item else [], methods=methods))
        categories.append(dict(category_id=name, mount_mode="base" if base else "selected", slots=slots, python_apis=apis))
    return json.dumps({"schema": "variant1.astb.catalog.v1", "schema_revision": "6", "categories": categories},
                      ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def read_selection(profile, key):
    path = profile / "data/astb/astb.sqlite3"
    with closing(sqlite3.connect(path.resolve(strict=True).as_uri() + "?mode=ro", uri=True)) as db:
        db.row_factory = sqlite3.Row
        return dict(db.execute("SELECT * FROM astb_chat_runtime WHERE chat_id=?", ("worker:automation:" + key,)).fetchone())


def select_assignment(profile, key, category, bindings=None):
    """Record a historical selection in a stopped fixture. Never run a scheduler."""
    assert not (profile / "backend.json").exists()
    base = profile / "data/astb"
    if bindings is None:
        with closing(sqlite3.connect((base / "kernel-mounts.sqlite3").resolve(strict=True).as_uri() + "?mode=ro",
                                     uri=True)) as db:
            bindings = min((json.loads(row[0])["bindings"] for row in db.execute("SELECT source FROM catalog_layouts")),
                           key=len)
    assert category in ("build", "explore", "operate")
    source = _catalog_document(bindings)
    digest = sha256(source.encode()).hexdigest()
    release = f"astb.catalog.{digest[:24]}.v0"
    owner = "worker:automation:" + key
    base.mkdir(parents=True, exist_ok=True)
    with closing(sqlite3.connect(base / "astb.sqlite3")) as db, db:
        db.executescript((HOST / "sessions/interactive/schema.sql").read_text(encoding="utf-8"))
        db.executescript("""
            CREATE TABLE IF NOT EXISTS session_catalog_release(
                release_id TEXT PRIMARY KEY,content_sha256 TEXT,document_json TEXT,artifact_ref TEXT,status TEXT);
            CREATE TABLE IF NOT EXISTS astb_mount_history(
                chat_id TEXT,mount_revision INTEGER,catalog_release_id TEXT,category_id TEXT,reason TEXT,created_at REAL,
                PRIMARY KEY(chat_id,mount_revision));
        """)
        db.execute("INSERT OR IGNORE INTO session_catalog_release VALUES(?,?,?,?,'active')",
                   (release, digest, source, f"artifact://sha256/{digest}"))
        now = time.time()
        db.execute("""
            INSERT OR IGNORE INTO astb_chat_runtime(
                chat_id,lifecycle_state,action_surface,provider_tool_schema_revision,graph_revision,catalog_release_id,
                environment_digest,trust_profile,disclosure_profile_id,disclosure_profile_revision,
                creation_saga_state,mount_revision,created_at,updated_at)
            VALUES(?,'active','trusted-local.v1','ipython.portable.v6','worker.ipython.v2',?,?,'trusted-local.v1',
                'disclosure.topk.v1','1','worker:automation',0,?,?)
        """, (owner, release, digest, now, now))
        assert db.execute("""
            UPDATE astb_chat_runtime SET selected_category_id=?,mount_revision=mount_revision+1,updated_at=?
            WHERE chat_id=? AND catalog_release_id=? AND selected_category_id<>?
        """, (category, now, owner, release, category)).rowcount == 1
        db.execute("""
            INSERT INTO astb_mount_history
            SELECT chat_id,mount_revision,catalog_release_id,selected_category_id,'model_select',updated_at
            FROM astb_chat_runtime WHERE chat_id=?
        """, (owner,))
    return read_selection(profile, key)


def worker_selection(out, task, category):
    if category == "verify":
        assert read_selection(out.parent, task) == json.loads((out / "saved-worker").read_text())
    else:
        row = select_assignment(out.parent, task, category)
        assert row["mount_revision"] == {"build": 1, "explore": 2}[category]
        if category == "explore":
            (out / "saved-worker").write_text(json.dumps(row))

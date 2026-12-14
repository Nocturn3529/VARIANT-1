import sqlite3
from contextlib import closing
from pathlib import Path

from execution_hosts.storage_ownership import check_database


_HISTORY = """
SELECT c.child_id,c.child_chat_id,c.parent_chat_id,c.generation AS run_generation,
       r.run_id,c.status,c.created_at,c.started_at,c.completed_at,c.updated_at,
       CASE json_extract(c.outcome,'$.outcome.status')
           WHEN 'completed' THEN 'completed'
           WHEN 'blocked' THEN 'blocked'
           WHEN 'continuing' THEN 'continuing'
           ELSE 'unreported' END AS reported,
       COUNT(*) OVER () AS total,
       SUM(json_extract(c.outcome,'$.outcome.status')='blocked') OVER () AS blocked
FROM runtime_child c
JOIN runtime_child_run r ON r.child_id=c.child_id AND r.generation=c.generation AND r.job_id=c.job_id
JOIN work_job j ON j.job_id=c.job_id AND j.lease_epoch=r.lease_epoch
WHERE c.parent_chat_id=:chat AND (:child='' OR c.child_id=:child)
  AND c.child_chat_id<>:chat AND typeof(c.generation)='integer' AND c.generation BETWEEN 1 AND 9007199254740991
  AND length(CAST(c.child_id AS BLOB))=38 AND length(c.child_id)=38
  AND substr(c.child_id,1,6)='child_' AND substr(c.child_id,7) NOT GLOB '*[^a-f0-9]*'
  AND length(CAST(c.child_chat_id AS BLOB))=42 AND length(c.child_chat_id)=42
  AND substr(c.child_chat_id,1,10)='childchat_' AND substr(c.child_chat_id,11) NOT GLOB '*[^a-f0-9]*'
  AND typeof(r.run_id)='text' AND length(CAST(r.run_id AS BLOB))=48
  AND length(r.run_id)=48 AND r.run_id NOT GLOB '*[^a-f0-9]*'
  AND c.created_at BETWEEN 0 AND 253402300799 AND c.updated_at BETWEEN 0 AND 253402300799
  AND (c.started_at IS NULL OR c.started_at BETWEEN 0 AND 253402300799)
  AND (c.completed_at IS NULL OR c.completed_at BETWEEN 0 AND 253402300799)
  AND r.lease_epoch>0 AND r.lease_owner<>'' AND (j.status<>'running' OR j.lease_owner=r.lease_owner)
  AND j.kind='child.execute.v1' AND j.owner_kind='child' AND j.owner_id=c.child_id AND j.chat_id=:chat
  AND j.idempotency_key='child:'||c.child_id||':'||c.generation
  AND j.attempt=1 AND j.max_attempts=1
  AND (c.status,j.status) IN (('running','running'),('completed','succeeded'),('failed','failed'),
                              ('cancelled','cancelled'),('interrupted','unknown_effect'))
  AND json_valid(j.scope_json) AND json_valid(j.input_manifest_json)
  AND json_valid(c.assignment) AND json_valid(c.outcome)
  AND json_extract(j.scope_json,'$.chat_id')=:chat
  AND json_extract(j.input_manifest_json,'$.child_id')=c.child_id
  AND json_type(j.input_manifest_json,'$.generation')='integer'
  AND json_extract(j.input_manifest_json,'$.generation')=c.generation
  AND json_extract(c.assignment,'$.scope.chat_id')=:chat
  AND json_extract(c.assignment,'$.origin.chat_id')=:chat
  AND json_extract(c.outcome,'$.run_id')=r.run_id
  AND NOT EXISTS (SELECT 1 FROM runtime_child_tombstone WHERE parent_chat_id=:chat)
  AND NOT EXISTS (SELECT 1 FROM work_retired_chat WHERE chat_id IN (:chat,c.child_chat_id))
  AND c.child_id NOT IN (SELECT child_id FROM legacy.astb_child_handle)
  AND c.child_chat_id NOT IN (SELECT child_chat_id FROM legacy.astb_child_handle)
  AND c.job_id NOT IN (SELECT work_job_id FROM legacy.astb_child_handle)
ORDER BY c.created_at,c.child_id LIMIT :limit
"""


def _history(path, catalog, revision, chat, child, limit):
    work = check_database(Path(path), create_parent=False)
    with closing(sqlite3.connect(work.as_uri() + "?mode=ro", uri=True, timeout=.25)) as db:
        db.row_factory = sqlite3.Row
        db.execute("PRAGMA query_only=ON")
        db.execute("PRAGMA trusted_schema=OFF")
        tables = db.execute("""SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN
            ('runtime_child','runtime_child_run','runtime_child_tombstone','work_job','work_retired_chat')""")
        if tables.fetchone()[0] != 5:
            return []
        legacy = check_database(Path(catalog), create_parent=False)
        db.execute("ATTACH DATABASE ? AS legacy", (legacy.as_uri() + "?mode=ro",))
        db.execute("BEGIN")
        clock = db.execute("SELECT revision FROM legacy.astb_child_clock WHERE id=1").fetchone()
        if not clock or clock[0] != revision:
            return []
        return db.execute(_HISTORY, {"chat": chat, "child": child, "limit": limit}).fetchall()


def _agent(row, detail):
    value = {key: row[key] for key in (
        "child_id", "child_chat_id", "parent_chat_id", "run_generation", "run_id",
        "created_at", "updated_at", "started_at", "completed_at",
    )}
    uncertain = row["status"] in ("running", "interrupted")
    value.update(
        native_history=True, parent_child_id=None, name="Native agent",
        task="Read-only history. Open the native app to check this run.",
        status="unconfirmed" if uncertain else row["status"], cleanup=None,
        outcome={"status": row["reported"], "basis": None, "independently_verified": False},
    )
    if uncertain:
        value["prior_status"] = row["status"]
    if detail:
        value.update(report="", report_truncated=False, error="", terminal_reason="")
    return value


def operator_snapshot(manager, repository, chat, *, limit, child_id):
    snapshot = manager.inspection_snapshot(chat, limit=limit, child_id=child_id)
    if (child_id and snapshot["children"]) or chat.startswith(("childchat_", "worker:")):
        return snapshot
    cap = max(1, min(500, limit))
    try:
        rows = _history(repository.path, manager.path, snapshot["revision"], chat, child_id, cap)
    except (sqlite3.Error, OSError, ValueError):
        return snapshot
    if not rows:
        return snapshot
    children = snapshot["children"] + [_agent(row, bool(child_id)) for row in rows]
    children.sort(key=lambda row: (row["created_at"], row["child_id"]))
    total = snapshot["total"] + rows[0]["total"]
    return {**snapshot, "total": total, "blocked": snapshot["blocked"] + (rows[0]["blocked"] or 0),
            "truncated": not child_id and total > cap, "children": children[:cap]}

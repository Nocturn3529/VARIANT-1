CREATE TABLE IF NOT EXISTS coding_schema_migration (
    version INTEGER PRIMARY KEY,
    applied_at REAL NOT NULL,
    description TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS coding_repository (
    repository_id TEXT PRIMARY KEY,
    root TEXT NOT NULL,
    root_key TEXT NOT NULL,
    git_dir TEXT NOT NULL,
    common_dir TEXT NOT NULL,
    common_key TEXT NOT NULL,
    object_format TEXT NOT NULL,
    default_branch TEXT NOT NULL DEFAULT '',
    head_oid TEXT NOT NULL DEFAULT '',
    branch TEXT NOT NULL DEFAULT '',
    remotes_json TEXT NOT NULL DEFAULT '[]',
    scope_json TEXT NOT NULL DEFAULT '{}',
    revision INTEGER NOT NULL CHECK(revision > 0),
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL,
    last_error TEXT NOT NULL DEFAULT '',
    UNIQUE(common_key, object_format)
);

CREATE TABLE IF NOT EXISTS coding_worktree (
    worktree_id TEXT PRIMARY KEY,
    repository_id TEXT NOT NULL REFERENCES coding_repository(repository_id),
    root TEXT NOT NULL,
    root_key TEXT NOT NULL UNIQUE,
    branch TEXT NOT NULL DEFAULT '',
    base_ref TEXT NOT NULL,
    base_oid TEXT NOT NULL,
    head_oid TEXT NOT NULL DEFAULT '',
    purpose TEXT NOT NULL DEFAULT 'coding',
    state TEXT NOT NULL,
    dirty INTEGER NOT NULL DEFAULT 0,
    conflicted INTEGER NOT NULL DEFAULT 0,
    scope_json TEXT NOT NULL,
    lease_owner TEXT NOT NULL DEFAULT '',
    lease_expires_at REAL NOT NULL DEFAULT 0,
    revision INTEGER NOT NULL CHECK(revision > 0),
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL,
    retired_at REAL NOT NULL DEFAULT 0,
    last_error TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_coding_worktree_repo_state
    ON coding_worktree(repository_id, state, updated_at);

CREATE TABLE IF NOT EXISTS coding_operation (
    operation_id TEXT PRIMARY KEY,
    repository_id TEXT NOT NULL REFERENCES coding_repository(repository_id),
    worktree_id TEXT NOT NULL DEFAULT '',
    kind TEXT NOT NULL,
    idempotency_key TEXT,
    request_fingerprint TEXT NOT NULL,
    state TEXT NOT NULL,
    before_oid TEXT NOT NULL DEFAULT '',
    after_oid TEXT NOT NULL DEFAULT '',
    scope_json TEXT NOT NULL,
    result_json TEXT NOT NULL DEFAULT '{}',
    diagnostic TEXT NOT NULL DEFAULT '',
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL,
    UNIQUE(repository_id, idempotency_key)
);

CREATE TABLE IF NOT EXISTS coding_review (
    review_id TEXT PRIMARY KEY,
    repository_id TEXT NOT NULL REFERENCES coding_repository(repository_id),
    worktree_id TEXT NOT NULL DEFAULT '',
    root TEXT NOT NULL,
    target TEXT NOT NULL,
    base_ref TEXT NOT NULL DEFAULT '',
    base_oid TEXT NOT NULL DEFAULT '',
    head_ref TEXT NOT NULL DEFAULT '',
    head_oid TEXT NOT NULL DEFAULT '',
    status_fingerprint TEXT NOT NULL,
    patch_ref TEXT NOT NULL DEFAULT '',
    patch_sha256 TEXT NOT NULL,
    summary_json TEXT NOT NULL,
    state TEXT NOT NULL,
    approved_head_oid TEXT NOT NULL DEFAULT '',
    scope_json TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK(revision > 0),
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_coding_review_repo_time
    ON coding_review(repository_id, created_at DESC);

CREATE TABLE IF NOT EXISTS coding_review_file (
    review_id TEXT NOT NULL REFERENCES coding_review(review_id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    path TEXT NOT NULL,
    original_path TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL,
    score INTEGER NOT NULL DEFAULT 0,
    old_mode TEXT NOT NULL DEFAULT '',
    new_mode TEXT NOT NULL DEFAULT '',
    old_oid TEXT NOT NULL DEFAULT '',
    new_oid TEXT NOT NULL DEFAULT '',
    additions INTEGER,
    deletions INTEGER,
    binary INTEGER NOT NULL DEFAULT 0,
    patch_ref TEXT NOT NULL DEFAULT '',
    PRIMARY KEY(review_id, position),
    UNIQUE(review_id, path)
);

CREATE TABLE IF NOT EXISTS coding_review_finding (
    finding_id TEXT PRIMARY KEY,
    review_id TEXT NOT NULL REFERENCES coding_review(review_id),
    path TEXT NOT NULL,
    line INTEGER NOT NULL DEFAULT 0,
    side TEXT NOT NULL DEFAULT 'new',
    severity TEXT NOT NULL DEFAULT 'note',
    title TEXT NOT NULL DEFAULT '',
    body TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'open',
    scope_json TEXT NOT NULL,
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL
);

CREATE TABLE IF NOT EXISTS coding_check_run (
    check_run_id TEXT PRIMARY KEY,
    review_id TEXT NOT NULL REFERENCES coding_review(review_id),
    recipe TEXT NOT NULL,
    argv_json TEXT NOT NULL,
    state TEXT NOT NULL,
    exit_code INTEGER,
    head_oid TEXT NOT NULL,
    status_fingerprint TEXT NOT NULL,
    log_ref TEXT NOT NULL DEFAULT '',
    log_sha256 TEXT NOT NULL DEFAULT '',
    duration_ms REAL NOT NULL DEFAULT 0,
    scope_json TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK(revision > 0),
    created_at REAL NOT NULL,
    started_at REAL NOT NULL DEFAULT 0,
    completed_at REAL NOT NULL DEFAULT 0,
    diagnostic TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS coding_event (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id TEXT NOT NULL UNIQUE,
    aggregate_kind TEXT NOT NULL,
    aggregate_id TEXT NOT NULL,
    aggregate_revision INTEGER NOT NULL,
    event_type TEXT NOT NULL,
    scope_json TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    created_at REAL NOT NULL
);

CREATE TRIGGER IF NOT EXISTS trg_coding_review_evidence_immutable
BEFORE UPDATE OF
    repository_id, worktree_id, root, target, base_ref, base_oid,
    head_ref, head_oid, status_fingerprint, patch_ref, patch_sha256,
    summary_json, scope_json, created_at
ON coding_review
BEGIN
    SELECT RAISE(ABORT, 'coding review evidence is immutable');
END;
CREATE TRIGGER IF NOT EXISTS trg_coding_review_file_update_immutable
BEFORE UPDATE ON coding_review_file
BEGIN
    SELECT RAISE(ABORT, 'coding review files are immutable');
END;
CREATE TRIGGER IF NOT EXISTS trg_coding_review_file_delete_immutable
BEFORE DELETE ON coding_review_file
BEGIN
    SELECT RAISE(ABORT, 'coding review files are immutable');
END;
CREATE TRIGGER IF NOT EXISTS trg_coding_event_update_immutable
BEFORE UPDATE ON coding_event
BEGIN
    SELECT RAISE(ABORT, 'coding events are append-only');
END;
CREATE TRIGGER IF NOT EXISTS trg_coding_event_delete_immutable
BEFORE DELETE ON coding_event
BEGIN
    SELECT RAISE(ABORT, 'coding events are append-only');
END;

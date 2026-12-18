CREATE TABLE IF NOT EXISTS work_schema_migration (
    version INTEGER PRIMARY KEY,
    applied_at REAL NOT NULL,
    description TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS work_event (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id TEXT NOT NULL UNIQUE,
    aggregate_kind TEXT NOT NULL,
    aggregate_id TEXT NOT NULL,
    aggregate_version INTEGER NOT NULL CHECK(aggregate_version > 0),
    event_type TEXT NOT NULL,
    scope_json TEXT NOT NULL,
    actor_kind TEXT NOT NULL,
    actor_id TEXT NOT NULL,
    correlation_id TEXT NOT NULL DEFAULT '',
    causation_id TEXT NOT NULL DEFAULT '',
    idempotency_key TEXT NOT NULL DEFAULT '',
    request_fingerprint TEXT NOT NULL,
    payload_ref TEXT NOT NULL DEFAULT '',
    payload_json TEXT NOT NULL DEFAULT '{}',
    created_at REAL NOT NULL,
    UNIQUE(aggregate_kind, aggregate_id, aggregate_version)
);
CREATE INDEX IF NOT EXISTS idx_work_event_aggregate
    ON work_event(aggregate_kind, aggregate_id, sequence);
CREATE INDEX IF NOT EXISTS idx_work_event_type
    ON work_event(event_type, sequence);
CREATE INDEX IF NOT EXISTS idx_work_event_correlation
    ON work_event(correlation_id, sequence);
CREATE UNIQUE INDEX IF NOT EXISTS uq_work_event_idempotency
    ON work_event(aggregate_kind, aggregate_id, idempotency_key)
    WHERE idempotency_key <> '';
CREATE TRIGGER IF NOT EXISTS trg_work_event_no_update
BEFORE UPDATE ON work_event
BEGIN
    SELECT RAISE(ABORT, 'work_event is append-only');
END;
CREATE TRIGGER IF NOT EXISTS trg_work_event_no_delete
BEFORE DELETE ON work_event
BEGIN
    SELECT RAISE(ABORT, 'work_event is append-only');
END;

CREATE TABLE IF NOT EXISTS work_outbox (
    outbox_id TEXT PRIMARY KEY,
    event_id TEXT NOT NULL UNIQUE,
    event_sequence INTEGER NOT NULL UNIQUE,
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK(status IN ('pending','leased','delivered','dead')),
    attempts INTEGER NOT NULL DEFAULT 0,
    available_at REAL NOT NULL,
    lease_owner TEXT NOT NULL DEFAULT '',
    lease_epoch INTEGER NOT NULL DEFAULT 0,
    lease_expires_at REAL,
    last_error TEXT NOT NULL DEFAULT '',
    created_at REAL NOT NULL,
    delivered_at REAL,
    FOREIGN KEY(event_id) REFERENCES work_event(event_id)
);
CREATE INDEX IF NOT EXISTS idx_work_outbox_delivery
    ON work_outbox(status, available_at, event_sequence);
CREATE INDEX IF NOT EXISTS idx_work_outbox_unsettled_sequence
    ON work_outbox(event_sequence) WHERE status IN ('pending','leased');

CREATE TABLE IF NOT EXISTS work_retired_chat (
    chat_id TEXT PRIMARY KEY NOT NULL CHECK (chat_id <> ''),
    retired_at REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS work_job (
    job_id TEXT PRIMARY KEY,
    owner_kind TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    status TEXT NOT NULL
        CHECK(status IN ('queued','leased','running','waiting','paused',
                         'succeeded','failed','cancelled','unknown_effect')),
    scope_json TEXT NOT NULL,
    chat_id TEXT NOT NULL DEFAULT '',
    workspace_id TEXT NOT NULL DEFAULT '',
    goal_id TEXT NOT NULL DEFAULT '',
    priority INTEGER NOT NULL DEFAULT 0,
    revision INTEGER NOT NULL DEFAULT 1,
    input_manifest_json TEXT NOT NULL DEFAULT '{}',
    artifact_refs_json TEXT NOT NULL DEFAULT '[]',
    lease_owner TEXT NOT NULL DEFAULT '',
    lease_epoch INTEGER NOT NULL DEFAULT 0,
    lease_expires_at REAL,
    continuation INTEGER NOT NULL DEFAULT 0,
    sync_handler INTEGER NOT NULL DEFAULT 0,
    attempt INTEGER NOT NULL DEFAULT 0,
    max_attempts INTEGER NOT NULL DEFAULT 1,
    retry_policy_json TEXT NOT NULL DEFAULT '{}',
    progress_json TEXT NOT NULL DEFAULT '{}',
    event_cursor INTEGER NOT NULL DEFAULT 0,
    result_ref TEXT NOT NULL DEFAULT '',
    diagnostics_ref TEXT NOT NULL DEFAULT '',
    idempotency_key TEXT NOT NULL DEFAULT '',
    request_fingerprint TEXT NOT NULL,
    cancel_requested INTEGER NOT NULL DEFAULT 0,
    cancel_reason TEXT NOT NULL DEFAULT '',
    available_at REAL NOT NULL,
    created_at REAL NOT NULL,
    started_at REAL,
    heartbeat_at REAL,
    updated_at REAL NOT NULL,
    completed_at REAL,
    error TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_work_job_ready
    ON work_job(status, available_at, priority DESC, created_at, job_id);
CREATE INDEX IF NOT EXISTS idx_work_job_scope
    ON work_job(chat_id, workspace_id, goal_id, status, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_work_job_owner
    ON work_job(owner_kind, owner_id, status, updated_at DESC);
CREATE UNIQUE INDEX IF NOT EXISTS uq_work_job_idempotency
    ON work_job(owner_kind, owner_id, kind, idempotency_key)
    WHERE idempotency_key <> '';

CREATE TABLE IF NOT EXISTS work_artifact_object (
    artifact_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    scope_json TEXT NOT NULL,
    current_revision INTEGER NOT NULL DEFAULT 0,
    version INTEGER NOT NULL DEFAULT 1,
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL,
    tombstoned_at REAL
);

CREATE TABLE IF NOT EXISTS work_artifact_revision (
    artifact_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    content_ref TEXT NOT NULL,
    media_type TEXT NOT NULL DEFAULT '',
    metadata_json TEXT NOT NULL DEFAULT '{}',
    created_at REAL NOT NULL,
    PRIMARY KEY(artifact_id, revision),
    FOREIGN KEY(artifact_id) REFERENCES work_artifact_object(artifact_id)
);

CREATE TABLE IF NOT EXISTS work_artifact_link (
    link_id TEXT PRIMARY KEY,
    artifact_id TEXT NOT NULL,
    artifact_revision INTEGER NOT NULL,
    owner_kind TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    role TEXT NOT NULL,
    created_at REAL NOT NULL,
    FOREIGN KEY(artifact_id, artifact_revision)
        REFERENCES work_artifact_revision(artifact_id, revision)
);
CREATE INDEX IF NOT EXISTS idx_work_artifact_link_owner
    ON work_artifact_link(owner_kind, owner_id, role);

CREATE TABLE IF NOT EXISTS work_operation (
    operation_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    status TEXT NOT NULL
        CHECK(status IN ('planned','running','succeeded','failed',
                         'cancelled','unknown_effect')),
    scope_json TEXT NOT NULL,
    idempotency_key TEXT NOT NULL DEFAULT '',
    request_fingerprint TEXT NOT NULL,
    request_json TEXT NOT NULL DEFAULT '{}',
    response_json TEXT NOT NULL DEFAULT '{}',
    effect_ref TEXT NOT NULL DEFAULT '',
    revision INTEGER NOT NULL DEFAULT 1,
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL,
    completed_at REAL,
    error TEXT NOT NULL DEFAULT ''
);
CREATE UNIQUE INDEX IF NOT EXISTS uq_work_operation_idempotency
    ON work_operation(kind, idempotency_key)
    WHERE idempotency_key <> '';
CREATE INDEX IF NOT EXISTS idx_work_operation_recovery
    ON work_operation(status, updated_at);
CREATE INDEX IF NOT EXISTS idx_work_operation_chat_activity
    ON work_operation(json_extract(scope_json,'$.chat_id'),updated_at DESC);
CREATE TABLE IF NOT EXISTS work_operation_clock(id INTEGER PRIMARY KEY CHECK(id=1),revision INTEGER NOT NULL);
INSERT OR IGNORE INTO work_operation_clock VALUES (1,0);
CREATE TRIGGER IF NOT EXISTS work_operation_insert_clock AFTER INSERT ON work_operation
BEGIN UPDATE work_operation_clock SET revision=revision+1 WHERE id=1; END;
CREATE TRIGGER IF NOT EXISTS work_operation_update_clock AFTER UPDATE ON work_operation
BEGIN UPDATE work_operation_clock SET revision=revision+1 WHERE id=1; END;
CREATE TRIGGER IF NOT EXISTS work_operation_delete_clock AFTER DELETE ON work_operation
BEGIN UPDATE work_operation_clock SET revision=revision+1 WHERE id=1; END;

CREATE TABLE IF NOT EXISTS work_interaction (
    interaction_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    owner_kind TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    status TEXT NOT NULL CHECK(status IN (
        'open','answered','skipped','timed_out',
        'dismissed','cancelled'
    )),
    prompt TEXT NOT NULL,
    schema_json TEXT NOT NULL DEFAULT '{}',
    response_json TEXT NOT NULL DEFAULT '{}',
    metadata_json TEXT NOT NULL DEFAULT '{}',
    scope_json TEXT NOT NULL,
    request_fingerprint TEXT NOT NULL,
    idempotency_key TEXT NOT NULL DEFAULT '',
    version INTEGER NOT NULL DEFAULT 1,
    expires_at REAL,
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL,
    resolved_at REAL
);
CREATE UNIQUE INDEX IF NOT EXISTS uq_work_interaction_idempotency
    ON work_interaction(owner_kind, owner_id, kind, idempotency_key)
    WHERE idempotency_key <> '';
CREATE INDEX IF NOT EXISTS idx_work_interaction_open
    ON work_interaction(status, created_at, interaction_id);

CREATE TABLE IF NOT EXISTS work_projection_state (
    projection_name TEXT PRIMARY KEY,
    last_sequence INTEGER NOT NULL DEFAULT 0,
    state_json TEXT NOT NULL DEFAULT '{}',
    updated_at REAL NOT NULL
);

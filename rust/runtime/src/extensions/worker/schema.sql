CREATE TABLE IF NOT EXISTS extension_worker_operation_v2(
    operation_id TEXT PRIMARY KEY,
    dedupe_key TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    request_fingerprint TEXT NOT NULL,
    package_id TEXT NOT NULL,
    package_digest TEXT NOT NULL,
    contribution_id TEXT NOT NULL,
    handler TEXT NOT NULL,
    effect_class TEXT NOT NULL,
    status TEXT NOT NULL CHECK(status IN ('prepared','dispatched','succeeded','failed','unknown_effect')),
    arguments_json TEXT NOT NULL,
    context_json TEXT NOT NULL,
    result_json TEXT NOT NULL DEFAULT '',
    error_json TEXT NOT NULL DEFAULT '',
    attempt_count INTEGER NOT NULL DEFAULT 0,
    worker_generation INTEGER NOT NULL DEFAULT 0,
    prepared_at REAL NOT NULL,
    dispatched_at REAL NOT NULL DEFAULT 0,
    finished_at REAL NOT NULL DEFAULT 0,
    UNIQUE(package_digest,contribution_id,dedupe_key));
CREATE INDEX IF NOT EXISTS extension_worker_operation_status_idx
ON extension_worker_operation_v2(status,prepared_at);
CREATE TABLE IF NOT EXISTS extension_worker_migration(name TEXT PRIMARY KEY);

CREATE TABLE IF NOT EXISTS kernel_cell_ledger (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    execution_id TEXT NOT NULL UNIQUE,
    chat_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    outer_tool_call_id TEXT NOT NULL,
    kernel_generation INTEGER NOT NULL,
    workspace_revision INTEGER NOT NULL,
    workspace_fingerprint TEXT NOT NULL,
    workspace_root_ids_json TEXT NOT NULL,
    work_scope_json TEXT NOT NULL,
    source_ref TEXT NOT NULL,
    source_sha256 TEXT NOT NULL,
    result_ref TEXT NOT NULL,
    result_sha256 TEXT NOT NULL,
    status TEXT NOT NULL,
    execution_count INTEGER NOT NULL,
    started_at REAL NOT NULL,
    completed_at REAL NOT NULL,
    duration_ms REAL NOT NULL,
    error_code TEXT NOT NULL,
    created_at REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS kernel_cell_admission (
    execution_id TEXT PRIMARY KEY,
    instance_id TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    created_at REAL NOT NULL
);

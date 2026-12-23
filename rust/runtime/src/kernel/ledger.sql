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
CREATE INDEX IF NOT EXISTS kernel_cell_ledger_chat_sequence_idx
    ON kernel_cell_ledger(chat_id, sequence);
CREATE TABLE IF NOT EXISTS kernel_cell_admission (
    execution_id TEXT PRIMARY KEY,
    instance_id TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    created_at REAL NOT NULL
);
CREATE TRIGGER IF NOT EXISTS kernel_cell_admission_no_update
BEFORE UPDATE ON kernel_cell_admission BEGIN
    SELECT RAISE(ABORT, 'kernel admission evidence is append-only');
END;
CREATE TRIGGER IF NOT EXISTS kernel_cell_admission_no_delete
BEFORE DELETE ON kernel_cell_admission BEGIN
    SELECT RAISE(ABORT, 'kernel admission evidence is append-only');
END;
CREATE TRIGGER IF NOT EXISTS kernel_cell_ledger_no_update
BEFORE UPDATE ON kernel_cell_ledger
BEGIN
    SELECT RAISE(ABORT, 'kernel cell ledger is append-only');
END;
CREATE TRIGGER IF NOT EXISTS kernel_cell_ledger_no_delete
BEFORE DELETE ON kernel_cell_ledger
BEGIN
    SELECT RAISE(ABORT, 'kernel cell ledger is append-only');
END;
CREATE TABLE IF NOT EXISTS kernel_generation_watermark (
    chat_id TEXT PRIMARY KEY,
    generation INTEGER NOT NULL CHECK (generation > 0)
);
CREATE TABLE IF NOT EXISTS kernel_chat_tombstone (
    chat_id TEXT NOT NULL PRIMARY KEY,
    generation INTEGER NOT NULL CHECK (generation >= 0),
    requested_at REAL NOT NULL,
    completed_at REAL
);
CREATE TRIGGER IF NOT EXISTS kernel_chat_tombstone_no_delete
BEFORE DELETE ON kernel_chat_tombstone
BEGIN
    SELECT RAISE(ABORT, 'kernel tombstones are permanent');
END;
CREATE TRIGGER IF NOT EXISTS kernel_chat_tombstone_only_complete
BEFORE UPDATE ON kernel_chat_tombstone
WHEN OLD.completed_at IS NOT NULL OR NEW.completed_at IS NULL
    OR NEW.chat_id != OLD.chat_id OR NEW.generation != OLD.generation
    OR NEW.requested_at != OLD.requested_at
BEGIN
    SELECT RAISE(ABORT, 'kernel tombstones may only complete once');
END;
CREATE INDEX IF NOT EXISTS kernel_cell_origin
    ON kernel_cell_ledger(chat_id, run_id, outer_tool_call_id);

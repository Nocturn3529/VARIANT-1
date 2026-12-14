CREATE TABLE IF NOT EXISTS runtime_child (
    child_id TEXT PRIMARY KEY,
    child_chat_id TEXT NOT NULL UNIQUE,
    parent_chat_id TEXT NOT NULL,
    origin_sha256 TEXT NOT NULL UNIQUE,
    request_sha256 TEXT NOT NULL,
    assignment TEXT NOT NULL,
    name TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK(generation>0),
    job_id TEXT NOT NULL UNIQUE,
    status TEXT NOT NULL CHECK(status IN ('queued','running','completed','failed','cancelled','interrupted')),
    outcome TEXT NOT NULL DEFAULT '{}',
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL,
    started_at REAL,
    completed_at REAL,
    FOREIGN KEY(job_id) REFERENCES work_job(job_id)
);
CREATE INDEX IF NOT EXISTS runtime_child_parent ON runtime_child(parent_chat_id,created_at DESC);
CREATE TABLE IF NOT EXISTS runtime_child_run (
    child_id TEXT NOT NULL REFERENCES runtime_child(child_id) ON DELETE CASCADE,
    generation INTEGER NOT NULL CHECK(generation>0),
    run_id TEXT NOT NULL,
    job_id TEXT NOT NULL,
    lease_epoch INTEGER NOT NULL,
    lease_owner TEXT NOT NULL,
    PRIMARY KEY(child_id,generation),
    UNIQUE(child_id,run_id)
);
CREATE TABLE IF NOT EXISTS runtime_child_message (
    message_id TEXT PRIMARY KEY,
    child_id TEXT NOT NULL REFERENCES runtime_child(child_id) ON DELETE CASCADE,
    generation INTEGER NOT NULL,
    direction TEXT NOT NULL,
    text TEXT NOT NULL,
    created_at REAL NOT NULL,
    consumed_at REAL
);
CREATE INDEX IF NOT EXISTS runtime_child_inbox ON runtime_child_message(child_id,generation,direction,consumed_at,created_at);
CREATE TABLE IF NOT EXISTS runtime_child_change(
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    child_id TEXT NOT NULL,
    generation INTEGER NOT NULL,
    status TEXT NOT NULL,
    updated_at REAL NOT NULL
);
CREATE INDEX IF NOT EXISTS runtime_child_changes_by_child ON runtime_child_change(child_id,sequence);
CREATE TRIGGER IF NOT EXISTS runtime_child_new AFTER INSERT ON runtime_child
BEGIN
    INSERT INTO runtime_child_change(child_id,generation,status,updated_at) VALUES(NEW.child_id,NEW.generation,NEW.status,NEW.updated_at);
END;
CREATE TRIGGER IF NOT EXISTS runtime_child_update AFTER UPDATE ON runtime_child
BEGIN
    INSERT INTO runtime_child_change(child_id,generation,status,updated_at) VALUES(NEW.child_id,NEW.generation,NEW.status,NEW.updated_at);
END;
CREATE TRIGGER IF NOT EXISTS runtime_child_job_terminal AFTER UPDATE OF status ON work_job
WHEN NEW.kind='child.execute.v1' AND NEW.status IN ('succeeded','failed','cancelled','unknown_effect')
BEGIN
    UPDATE runtime_child SET status=CASE NEW.status
        WHEN 'cancelled' THEN 'cancelled' WHEN 'failed' THEN 'failed' ELSE 'interrupted' END,
        completed_at=NEW.updated_at, updated_at=NEW.updated_at
    WHERE job_id=NEW.job_id AND status IN ('queued','running');
END;
CREATE TABLE IF NOT EXISTS runtime_child_tombstone(
    parent_chat_id TEXT PRIMARY KEY,
    started_at REAL NOT NULL,
    completed_at REAL
);

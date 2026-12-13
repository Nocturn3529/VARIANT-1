use super::{validate_version, SCHEMA_VERSION};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use std::path::Path;
use std::time::Duration;

const SCHEMA: &str = "
CREATE TABLE conversation_schema_migration (
    version INTEGER PRIMARY KEY,
    applied_at REAL NOT NULL,
    description TEXT NOT NULL DEFAULT ''
);

CREATE TABLE conversation (
    conversation_id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    default_branch_id TEXT NOT NULL DEFAULT '',
    pinned INTEGER NOT NULL DEFAULT 0,
    archived INTEGER NOT NULL DEFAULT 0,
    version INTEGER NOT NULL DEFAULT 1,
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL,
    tombstoned_at REAL
);
CREATE INDEX idx_conversation_list
    ON conversation(tombstoned_at, pinned DESC, updated_at DESC);

CREATE TABLE conversation_branch (
    branch_id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL,
    name TEXT NOT NULL,
    base_node_id TEXT NOT NULL DEFAULT '',
    head_node_id TEXT NOT NULL DEFAULT '',
    parent_branch_id TEXT NOT NULL DEFAULT '',
    runtime_chat_id TEXT NOT NULL DEFAULT '',
    runtime_thread_id TEXT NOT NULL DEFAULT '',
    runtime_run_id TEXT NOT NULL DEFAULT '',
    runtime_fork_mode TEXT NOT NULL DEFAULT 'fresh'
        CHECK(runtime_fork_mode IN ('pending','snapshot','fresh')),
    runtime_fork_reason TEXT NOT NULL DEFAULT '',
    version INTEGER NOT NULL DEFAULT 1,
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL,
    tombstoned_at REAL,
    FOREIGN KEY(conversation_id) REFERENCES conversation(conversation_id)
);
CREATE INDEX idx_conversation_branch_list
    ON conversation_branch(conversation_id, tombstoned_at, created_at);

CREATE TABLE conversation_node (
    node_id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL,
    role TEXT NOT NULL,
    content_json TEXT NOT NULL,
    content_text TEXT NOT NULL DEFAULT '',
    content_ref TEXT NOT NULL DEFAULT '',
    preview TEXT NOT NULL DEFAULT '',
    metadata_json TEXT NOT NULL DEFAULT '{}',
    turn_id TEXT NOT NULL DEFAULT '',
    created_at REAL NOT NULL,
    FOREIGN KEY(conversation_id) REFERENCES conversation(conversation_id)
);
CREATE INDEX idx_conversation_node_time
    ON conversation_node(conversation_id, created_at, node_id);

CREATE TABLE conversation_edge (
    edge_id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL,
    from_node_id TEXT,
    to_node_id TEXT NOT NULL,
    kind TEXT NOT NULL
        CHECK(kind IN ('continuation','fork','merge','edit','replay')),
    metadata_json TEXT NOT NULL DEFAULT '{}',
    created_at REAL NOT NULL,
    FOREIGN KEY(conversation_id) REFERENCES conversation(conversation_id),
    FOREIGN KEY(from_node_id) REFERENCES conversation_node(node_id),
    FOREIGN KEY(to_node_id) REFERENCES conversation_node(node_id),
    UNIQUE(from_node_id, to_node_id, kind)
);
CREATE INDEX idx_conversation_edge_to
    ON conversation_edge(conversation_id, to_node_id, created_at);

CREATE INDEX idx_assistant_node_run
    ON conversation_node(conversation_id, json_extract(metadata_json, '$.run_id'))
    WHERE role='assistant';

CREATE TABLE conversation_turn (
    turn_id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL,
    branch_id TEXT NOT NULL,
    user_node_id TEXT NOT NULL DEFAULT '',
    assistant_node_id TEXT NOT NULL DEFAULT '',
    run_id TEXT NOT NULL DEFAULT '',
    receipt_json TEXT NOT NULL DEFAULT '{}',
    status TEXT NOT NULL,
    version INTEGER NOT NULL DEFAULT 1,
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL,
    FOREIGN KEY(conversation_id) REFERENCES conversation(conversation_id),
    FOREIGN KEY(branch_id) REFERENCES conversation_branch(branch_id)
);
CREATE INDEX idx_conversation_turn_branch
    ON conversation_turn(branch_id, created_at, turn_id);

CREATE TABLE conversation_reflog (
    reflog_id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL,
    branch_id TEXT NOT NULL,
    old_head_node_id TEXT NOT NULL DEFAULT '',
    new_head_node_id TEXT NOT NULL DEFAULT '',
    operation TEXT NOT NULL,
    actor TEXT NOT NULL,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    created_at REAL NOT NULL,
    FOREIGN KEY(conversation_id) REFERENCES conversation(conversation_id),
    FOREIGN KEY(branch_id) REFERENCES conversation_branch(branch_id)
);
CREATE INDEX idx_conversation_reflog_branch
    ON conversation_reflog(branch_id, created_at DESC);

CREATE TRIGGER trg_conversation_node_no_update
BEFORE UPDATE ON conversation_node BEGIN
    SELECT RAISE(ABORT, 'conversation_node is immutable');
END;
CREATE TRIGGER trg_conversation_node_no_delete
BEFORE DELETE ON conversation_node BEGIN
    SELECT RAISE(ABORT, 'conversation_node is immutable');
END;
CREATE TRIGGER trg_conversation_edge_no_update
BEFORE UPDATE ON conversation_edge BEGIN
    SELECT RAISE(ABORT, 'conversation_edge is immutable');
END;
CREATE TRIGGER trg_conversation_edge_no_delete
BEFORE DELETE ON conversation_edge BEGIN
    SELECT RAISE(ABORT, 'conversation_edge is immutable');
END;
CREATE TRIGGER trg_conversation_reflog_no_update
BEFORE UPDATE ON conversation_reflog BEGIN
    SELECT RAISE(ABORT, 'conversation_reflog is append-only');
END;
CREATE TRIGGER trg_conversation_reflog_no_delete
BEFORE DELETE ON conversation_reflog BEGIN
    SELECT RAISE(ABORT, 'conversation_reflog is append-only');
END;
CREATE TABLE conversation_session_state (
    runtime_chat_id TEXT PRIMARY KEY,
    branch_id TEXT NOT NULL UNIQUE,
    state_json TEXT NOT NULL DEFAULT '{}',
    version INTEGER NOT NULL DEFAULT 1,
    updated_at REAL NOT NULL,
    FOREIGN KEY(branch_id) REFERENCES conversation_branch(branch_id)
);
CREATE UNIQUE INDEX uq_conversation_branch_runtime_chat
    ON conversation_branch(runtime_chat_id) WHERE runtime_chat_id <> '';
CREATE VIRTUAL TABLE conversation_node_fts USING fts5(
    node_id UNINDEXED, conversation_id UNINDEXED, role UNINDEXED, content, preview, tokenize='unicode61'
);
";

pub(super) fn open(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(Duration::ZERO)?;
    let mode: String = db.query_row("PRAGMA locking_mode=EXCLUSIVE", [], |r| r.get(0))?;
    ensure!(mode == "exclusive", "could not lock conversation store");
    let empty: bool = db.query_row("SELECT NOT EXISTS (SELECT 1 FROM sqlite_schema)", [], |r| {
        r.get(0)
    })?;
    if !empty {
        validate_version(&db)?;
        let ready: bool = db.query_row(
            "SELECT COUNT(*)=8 FROM sqlite_schema WHERE type='table' AND name IN (
                'conversation','conversation_branch','conversation_node','conversation_edge',
                'conversation_turn','conversation_reflog','conversation_session_state','conversation_schema_migration'
            )", [], |r| r.get(0))?;
        ensure!(ready, "incomplete conversation schema");
    }
    let wal: String = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
    ensure!(wal == "wal", "WAL unavailable for conversation store");
    db.pragma_update(None, "synchronous", "FULL")?;
    db.pragma_update(None, "foreign_keys", true)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Exclusive)?;
    if empty {
        tx.execute_batch(SCHEMA)?;
        tx.execute(
            "INSERT INTO conversation_schema_migration(version, applied_at, description)
             VALUES (?, ?, 'canonical SQL conversation DAG')",
            params![SCHEMA_VERSION, super::store::now()?],
        )?;
    }
    validate_version(&tx)?;
    tx.commit()?;
    Ok(db)
}

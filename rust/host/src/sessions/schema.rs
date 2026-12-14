use super::{validate_version, SCHEMA_VERSION};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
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

fn layout(db: &Connection, name: &str) -> Result<Vec<String>> {
    let mut stmt = db.prepare(
        "SELECT json_array('column',name,type,\"notnull\",dflt_value,pk,hidden)
         FROM pragma_table_xinfo(?1)
         UNION ALL SELECT json_array('key',\"table\",\"from\",\"to\",on_update,on_delete)
         FROM pragma_foreign_key_list(?1)
         UNION ALL SELECT json_array('unique',i.origin,i.partial,x.seqno,x.name,x.coll,x.desc)
         FROM pragma_index_list(?1) i JOIN pragma_index_xinfo(i.name) x
         WHERE i.\"unique\" AND x.key ORDER BY 1",
    )?;
    let rows = stmt.query_map([name], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn definition(sql: &str) -> String {
    let mut literal = false;
    sql.chars()
        .filter(|c| {
            if *c == '\'' {
                literal = !literal;
            }
            literal || !c.is_whitespace()
        })
        .collect()
}

fn upgrade(db: &Connection) -> Result<()> {
    validate_version(db)?;
    let reference = Connection::open_in_memory()?;
    reference.execute_batch(SCHEMA)?;
    let missing_id: bool = db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM pragma_table_xinfo('conversation_branch') WHERE name='runtime_chat_id')",
        [], |row| row.get(0)
    )?;
    if missing_id {
        db.execute_batch(
            "ALTER TABLE conversation_branch ADD COLUMN runtime_chat_id TEXT NOT NULL DEFAULT ''",
        )?;
    }
    let mut definitions = reference.prepare(
        "SELECT name,type,sql FROM sqlite_schema WHERE sql IS NOT NULL
         AND name NOT GLOB 'conversation_node_fts_*' ORDER BY type='table',name",
    )?;
    let mut rows = definitions.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        let kind: String = row.get(1)?;
        let expected: String = row.get(2)?;
        let existing: Option<String> = db
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE name=? AND type=?",
                params![name, kind],
                |row| row.get(0),
            )
            .optional()?;
        match existing {
            None if name == "conversation_node_fts" => continue,
            None if kind != "table" || name == "conversation_session_state" => {
                db.execute_batch(&expected)?;
            }
            Some(_) if kind == "table" && name != "conversation_node_fts" => {
                ensure!(
                    db.query_row(
                        "SELECT type='table' FROM pragma_table_list WHERE schema='main' AND name=?",
                        [&name],
                        |r| r.get::<_, bool>(0)
                    )? && layout(db, &name)? == layout(&reference, &name)?,
                    "incompatible conversation table {name}"
                );
            }
            Some(sql) => ensure!(
                definition(&sql) == definition(&expected),
                "incompatible conversation definition {name}"
            ),
            None => anyhow::bail!("incomplete conversation schema"),
        }
    }
    let needs_owners: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_branch WHERE runtime_chat_id='')",
        [],
        |r| r.get(0),
    )?;
    if needs_owners {
        ensure!(db.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND tbl_name='conversation_branch')",
            [], |r| r.get::<_,bool>(0)
        )?, "unexpected conversation ownership trigger");
        db.execute("UPDATE conversation_branch SET runtime_chat_id='chat:'||branch_id WHERE runtime_chat_id=''", [])?;
    }
    let verified = db.query_row(
        "SELECT NOT EXISTS(
            SELECT 1 FROM conversation_branch WHERE branch_id IS NULL OR branch_id='' OR
              typeof(runtime_chat_id)<>'text' OR runtime_chat_id='' OR trim(runtime_chat_id)<>runtime_chat_id OR
              instr(runtime_chat_id,char(0))>0
            UNION ALL
            SELECT 1 FROM conversation_session_state s LEFT JOIN conversation_branch b
              ON b.branch_id=s.branch_id AND b.runtime_chat_id=s.runtime_chat_id WHERE b.branch_id IS NULL)",
        [], |r| r.get::<_,bool>(0)
    )?;
    ensure!(verified, "invalid conversation ownership");
    Ok(())
}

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
    db.pragma_update(None, "synchronous", "FULL")?;
    db.pragma_update(None, "foreign_keys", true)?;
    super::SessionStore::migrate_schema(&mut db)?;
    let wal: String = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
    ensure!(wal == "wal", "WAL unavailable for conversation store");
    Ok(db)
}

impl super::SessionStore {
    pub fn migrate_schema(db: &mut Connection) -> Result<()> {
        let tx = db.transaction_with_behavior(TransactionBehavior::Exclusive)?;
        let empty: bool =
            tx.query_row("SELECT NOT EXISTS (SELECT 1 FROM sqlite_schema)", [], |r| {
                r.get(0)
            })?;
        if empty {
            tx.execute_batch(SCHEMA)?;
            tx.execute(
                "INSERT INTO conversation_schema_migration(version, applied_at, description)
             VALUES (?, ?, 'canonical SQL conversation DAG')",
                params![SCHEMA_VERSION, super::store::now()?],
            )?;
        } else {
            upgrade(&tx)?;
        }
        tx.commit()?;
        Ok(())
    }
}

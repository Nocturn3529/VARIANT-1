use super::{private_fields_scrubbed, state_limit, SessionStore, HASH_PREFIX};
use crate::sessions::id;
use anyhow::{ensure, Context, Result};
use flate2::{write::ZlibEncoder, Compression};
use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS agent_threads (
        thread_id TEXT PRIMARY KEY,
        head_seq INTEGER,
        head_snapshot_id TEXT,
        run_id TEXT NOT NULL DEFAULT '',
        source TEXT NOT NULL DEFAULT '',
        chat_id TEXT NOT NULL DEFAULT '',
        status TEXT NOT NULL DEFAULT '',
        title TEXT NOT NULL DEFAULT '',
        model TEXT NOT NULL DEFAULT '',
        resumable INTEGER NOT NULL DEFAULT 0,
        state_schema_version INTEGER NOT NULL DEFAULT 0,
        machine_revision TEXT NOT NULL DEFAULT '',
        action_surface TEXT NOT NULL DEFAULT '',
        provider_tool_schema_revision TEXT NOT NULL DEFAULT '',
        created_at REAL NOT NULL,
        updated_at REAL NOT NULL,
        terminal_at REAL,
        tombstoned_at REAL
    );
    CREATE TABLE IF NOT EXISTS agent_snapshots (
        thread_id TEXT NOT NULL,
        seq INTEGER NOT NULL,
        snapshot_id TEXT NOT NULL UNIQUE,
        parent_snapshot_id TEXT NOT NULL DEFAULT '',
        run_id TEXT NOT NULL DEFAULT '',
        completed_node TEXT NOT NULL,
        next_node TEXT NOT NULL,
        codec_version TEXT NOT NULL,
        privacy_revision INTEGER NOT NULL,
        state_blob BLOB NOT NULL,
        payload_sha256 TEXT NOT NULL,
        created_at REAL NOT NULL,
        updated_at REAL NOT NULL,
        PRIMARY KEY (thread_id, seq),
        FOREIGN KEY (thread_id) REFERENCES agent_threads(thread_id) ON DELETE CASCADE
    );
    CREATE INDEX IF NOT EXISTS idx_agent_threads_chat
        ON agent_threads(chat_id, source, updated_at DESC);
    CREATE INDEX IF NOT EXISTS idx_agent_threads_status
        ON agent_threads(status, updated_at DESC);
    CREATE TABLE IF NOT EXISTS snapshot_migrations (
        name TEXT PRIMARY KEY,
        applied_at REAL NOT NULL,
        rows_changed INTEGER NOT NULL DEFAULT 0,
        values_scrubbed INTEGER NOT NULL DEFAULT 0,
        details_json TEXT NOT NULL DEFAULT '{}'
    );";

struct Encoder {
    stream: ZlibEncoder<Vec<u8>>,
    hash: Sha256,
    remaining: usize,
}

impl Write for Encoder {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.remaining = self
            .remaining
            .checked_sub(bytes.len())
            .ok_or_else(|| io::Error::other("checkpoint too large"))?;
        self.stream.write_all(bytes)?;
        self.hash.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

pub(super) struct Serialized {
    id: String,
    bytes: Vec<u8>,
    hash: String,
}

impl Serialized {
    pub(super) fn from_state(graph: &Value) -> Result<Self> {
        ensure!(
            private_fields_scrubbed(graph),
            "checkpoint contains transient bytes"
        );
        let mut out = Encoder {
            stream: ZlibEncoder::new(Vec::new(), Compression::new(6)),
            hash: Sha256::new_with_prefix(HASH_PREFIX),
            remaining: state_limit()?,
        };
        let mut writer = io::BufWriter::new(&mut out);
        serde_json::to_writer(&mut writer, graph)?;
        writer.into_inner().map_err(|error| error.into_error())?;
        out.hash.update(b"}");
        Ok(Self {
            id: id("snap")?,
            bytes: out.stream.finish()?,
            hash: format!("{:x}", out.hash.finalize()),
        })
    }

    pub(super) fn reference(&self, run: &str, sequence: usize) -> Value {
        json!({"thread_id":run,"run_id":run,"sequence":sequence,"snapshot_id":self.id})
    }
}

fn check_format(db: &Connection) -> Result<()> {
    let (tables, known): (i64, i64) = db.query_row(
        "SELECT count(*),count(*) FILTER (WHERE name IN ('agent_threads','agent_snapshots','snapshot_migrations'))
         FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%'",
        [], |row| Ok((row.get(0)?, row.get(1)?)))?;
    ensure!(tables == 0 || (known == 3 && db.query_row(
        "SELECT count(*)=1 AND min(name)='native_full_state_v1' FROM snapshot_migrations",
        [], |row| row.get::<_,bool>(0))?), "incompatible checkpoint database");
    Ok(())
}

fn open(path: &Path) -> Result<Connection> {
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE;
    flags.insert(OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW);
    let db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(Duration::ZERO)?;
    db.pragma_update(None, "trusted_schema", false)?;
    db.pragma_update(None, "foreign_keys", true)?;
    check_format(&db)?;
    let mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
    ensure!(
        mode.eq_ignore_ascii_case("wal"),
        "checkpoint WAL unavailable"
    );
    db.pragma_update(None, "synchronous", "FULL")?;
    Ok(db)
}

pub(super) fn save(path: &Path, graph: &Value, rows: &[Serialized]) -> Result<()> {
    let mut db = open(path)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    append(&tx, graph, rows)?;
    tx.commit()?;
    Ok(())
}

fn append(tx: &rusqlite::Transaction<'_>, graph: &Value, rows: &[Serialized]) -> Result<()> {
    let latest = rows.last().context("missing checkpoint")?;
    let run = graph["run_id"].as_str().context("missing run")?;
    let stamp = graph["updated_at"]
        .as_f64()
        .context("missing checkpoint timestamp")?;
    let title = graph["title"].as_str().unwrap_or_default();
    let model: String = graph["task"]["model_name"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .take(500)
        .collect();
    tx.execute_batch(SCHEMA)?;
    tx.execute("INSERT OR IGNORE INTO snapshot_migrations(name,applied_at) VALUES('native_full_state_v1',?)",[stamp])?;
    let inserted = tx.execute(
        "INSERT INTO agent_threads(thread_id,head_seq,head_snapshot_id,run_id,source,chat_id,
            status,title,model,resumable,state_schema_version,machine_revision,action_surface,
            provider_tool_schema_revision,created_at,updated_at,terminal_at)
         VALUES(?1,?2,?3,?1,'chat',?4,?5,?6,?7,0,1,?8,?9,?10,?11,?11,?11)",
        params![
            run,
            rows.len(),
            latest.id,
            graph["chat_id"].as_str(),
            graph["status"].as_str(),
            title,
            model,
            graph["graph_revision"].as_str(),
            graph["action_surface"].as_str(),
            graph["provider_tool_schema_revision"].as_str(),
            stamp
        ],
    )?;
    ensure!(inserted == 1, "checkpoint owner unavailable");
    let mut parent = "";
    for (i, row) in rows.iter().enumerate() {
        let inserted=tx.execute(
            "INSERT INTO agent_snapshots(thread_id,seq,snapshot_id,parent_snapshot_id,run_id,
                 completed_node,next_node,codec_version,privacy_revision,state_blob,payload_sha256,created_at,updated_at)
             VALUES(?1,?2,?3,?4,?1,'finalize','end','json.zlib.v1',1,?5,?6,?7,?7)",
            params![run,i+1,row.id,parent,row.bytes,row.hash,stamp])?;
        ensure!(inserted == 1, "checkpoint insert failed");
        parent = &row.id;
    }
    Ok(())
}

impl SessionStore {
    pub fn rehearse_snapshot_write(copy: &mut Connection) -> Result<()> {
        ensure!(
            copy.path().is_none_or(str::is_empty),
            "expected a temporary database"
        );
        check_format(copy)?;
        ensure!(
            !copy
                .prepare(
                    "SELECT 1 FROM agent_threads t WHERE t.tombstoned_at IS NULL
             AND (t.head_seq IS NOT NULL OR t.head_snapshot_id IS NOT NULL)
             AND NOT EXISTS(SELECT 1 FROM agent_snapshots s WHERE s.thread_id=t.thread_id
             AND s.seq=t.head_seq AND s.snapshot_id=t.head_snapshot_id)"
                )?
                .exists([])?,
            "missing checkpoint head"
        );
        let trial = json!({"run_id":id("trial")?, "chat_id":id("chat")?, "status":"completed",
            "graph_revision":"trial", "action_surface":"trial",
            "provider_tool_schema_revision":"trial", "updated_at":crate::sessions::now()?});
        let sample = Serialized::from_state(&trial)?;
        let tx = copy.transaction_with_behavior(TransactionBehavior::Immediate)?;
        append(&tx, &trial, std::slice::from_ref(&sample))?;
        ensure!(
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_snapshots s JOIN agent_threads t
            ON t.thread_id=s.thread_id AND t.head_seq=s.seq AND t.head_snapshot_id=s.snapshot_id
            WHERE s.snapshot_id=? AND s.state_blob=? AND s.payload_sha256=?)",
                params![sample.id, sample.bytes, sample.hash],
                |r| r.get::<_, bool>(0)
            )?,
            "checkpoint write did not round trip"
        );
        tx.rollback()?;
        Ok(())
    }
}

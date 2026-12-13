use super::ToolCall;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use variant1_kernel_supervisor::bridge::canonicalize;

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn fingerprint(value: &Value) -> Result<String> {
    let mut copy = value.clone();
    canonicalize(&mut copy)?;
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(&copy)?)))
}

pub(super) struct Receipts(Mutex<Connection>);

impl Receipts {
    pub fn open(path: &Path) -> Result<Self> {
        let connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_secs(10))?;
        connection.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             CREATE TABLE IF NOT EXISTS kernel_worker_binding(
                chat_id TEXT PRIMARY KEY, source TEXT NOT NULL, key_hash TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS kernel_tool_admission(
                id TEXT PRIMARY KEY, chat_id TEXT NOT NULL, run_id TEXT NOT NULL, generation INTEGER NOT NULL,
                origin TEXT NOT NULL, capability TEXT NOT NULL, request_sha256 TEXT NOT NULL,
                admitted_at REAL NOT NULL);
             CREATE INDEX IF NOT EXISTS kernel_tool_origin ON kernel_tool_admission(chat_id,run_id);
             CREATE TABLE IF NOT EXISTS kernel_tool_outcome(
                id TEXT PRIMARY KEY REFERENCES kernel_tool_admission(id),
                status TEXT NOT NULL, code TEXT NOT NULL, result_sha256 TEXT NOT NULL,
                metadata TEXT NOT NULL, settled_at REAL NOT NULL);
             INSERT OR IGNORE INTO kernel_tool_outcome
                SELECT id,'unknown_effect','kernel_host_interrupted','','{}',unixepoch()
                FROM kernel_tool_admission WHERE id NOT IN (SELECT id FROM kernel_tool_outcome);"
        )?;
        Ok(Self(Mutex::new(connection)))
    }

    pub fn bind_worker(&self, chat: &str, source: &str, key: &str) -> Result<()> {
        let db = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("receipt lock failed"))?;
        let hash = fingerprint(&json!([source, key]))?;
        db.execute(
            "INSERT OR IGNORE INTO kernel_worker_binding VALUES (?,?,?)",
            params![chat, source, hash],
        )?;
        let owned:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM kernel_worker_binding WHERE chat_id=? AND source=? AND key_hash=?)",params![chat,source,hash],|r|r.get(0))?;
        ensure!(owned, "worker identity already bound to a different key");
        Ok(())
    }

    pub(super) fn pending_chat(&self, chat: &str) -> Result<usize> {
        let db = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("receipt lock failed"))?;
        Ok(db.query_row(
            "SELECT count(*) FROM kernel_tool_admission a
            WHERE chat_id=? AND NOT EXISTS(SELECT 1 FROM kernel_tool_outcome o WHERE o.id=a.id)",
            [chat],
            |r| r.get(0),
        )?)
    }

    pub fn admit(&self, call: &ToolCall) -> Result<String> {
        let id = fingerprint(&call.origin)?;
        let request = fingerprint(&call.args)?;
        let count = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("receipt lock failed"))?
            .execute(
                "INSERT OR IGNORE INTO kernel_tool_admission VALUES (?,?,?,?,?,?,?,?)",
                params![
                    id,
                    call.chat_id,
                    call.run_id,
                    call.generation,
                    call.origin.to_string(),
                    call.alias,
                    request,
                    now()
                ],
            )
            .context("cannot record capability admission")?;
        ensure!(count == 1, "duplicate capability invocation");
        Ok(id)
    }

    pub fn settle(&self, id: &str, reply: &Value, metadata: &Value) -> Result<Value> {
        let failed = reply["ok"] != true;
        let code = reply["error"]["code"].as_str().unwrap_or_default();
        let status = if reply["error"]["may_have_applied"] == true {
            "unknown_effect"
        } else if failed {
            "failed"
        } else {
            "ok"
        };
        let digest = fingerprint(reply)?;
        self.0
            .lock()
            .map_err(|_| anyhow::anyhow!("receipt lock failed"))?
            .execute(
                "INSERT INTO kernel_tool_outcome VALUES (?,?,?,?,?,?)",
                params![id, status, code, digest, metadata.to_string(), now()],
            )?;
        Ok(json!({"receipt_id":id,"status":status,"result_metadata":metadata}))
    }
}

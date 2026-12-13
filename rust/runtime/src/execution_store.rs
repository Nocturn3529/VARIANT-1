use anyhow::{anyhow, ensure, Context, Result};
use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

mod admission;
mod lifecycle;
mod model;
mod output;
mod query;
mod recovery;

pub use admission::{Reservation, TerminalLaunch};
pub use lifecycle::Transition;
use model::{canonical, object, Kind};
pub use model::{normalize_owner, normalize_recipe, normalize_scope};

pub const DEFAULT_LIVE_SPOOL_BYTES: usize = 4 * 1024 * 1024;

pub trait ExecutionArtifacts: Send + Sync {
    fn put_bytes(&self, data: &[u8], media_type: &str, kind: &str, scope: &str) -> Result<String>;
    fn read_bytes_scoped(&self, artifact_ref: &str, scope: &str) -> Result<Vec<u8>>;
}

pub struct ExecutionStore {
    path: PathBuf,
    writer: Mutex<Connection>,
    artifacts: Arc<dyn ExecutionArtifacts>,
    live_spool_bytes: i64,
}

pub fn new_execution_id(prefix: &str) -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("execution ID generation failed: {e}"))?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(format!("{prefix}_{:032x}", u128::from_be_bytes(bytes)))
}

fn now() -> Result<f64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64())
}

fn event(
    db: &Connection,
    kind: Kind,
    id: &str,
    name: &str,
    revision: i64,
    payload: &Value,
    at: f64,
) -> Result<()> {
    ensure!(
        !name.is_empty() && payload.is_object(),
        "invalid execution event"
    );
    db.execute(
        "INSERT INTO execution_event(event_id,entity_kind,entity_id,event_type,revision,payload_json,created_at)
         VALUES(?,?,?,?,?,?,?)",
        params![new_execution_id("evt")?,kind.name(),id,name,revision,canonical(payload)?,at],
    )?;
    Ok(())
}

impl ExecutionStore {
    pub fn open(
        path: impl AsRef<Path>,
        artifacts: Arc<dyn ExecutionArtifacts>,
        live_spool_bytes: usize,
    ) -> Result<Self> {
        let path = std::path::absolute(path)?;
        std::fs::create_dir_all(
            path.parent()
                .context("missing execution database directory")?,
        )?;
        let mut conn = Connection::open(&path)?;
        conn.busy_timeout(Duration::from_secs(30))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;",
        )?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(include_str!("execution_store/schema.sql"))?;
        tx.commit()?;
        Ok(Self {
            path,
            writer: Mutex::new(conn),
            artifacts,
            live_spool_bytes: live_spool_bytes.clamp(64, 256 * 1024 * 1024) as i64,
        })
    }

    fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut db = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::from_secs(30))?;
        let tx = db.transaction()?;
        let value = f(&tx)?;
        tx.commit()?;
        Ok(value)
    }

    fn write<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut db = self
            .writer
            .lock()
            .map_err(|_| anyhow!("execution writer poisoned"))?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = f(&tx)?;
        tx.commit()?;
        Ok(value)
    }

    pub fn record_action(
        &self,
        kind: &str,
        id: &str,
        event_type: &str,
        payload: &Value,
    ) -> Result<()> {
        let kind = Kind::parse(kind)?;
        self.write(|db| {
            let revision = db
                .query_row(
                    &format!(
                        "SELECT revision FROM {} WHERE {}=?",
                        kind.table(),
                        kind.key()
                    ),
                    [id],
                    |r| r.get(0),
                )
                .with_context(|| kind.missing(id))?;
            event(db, kind, id, event_type, revision, payload, now()?)
        })
    }
}

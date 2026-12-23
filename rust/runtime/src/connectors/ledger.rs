use super::{dispatch::unresolved, err, MAX_FRAME};
use anyhow::{anyhow, ensure, Result};
use rusqlite::{params, Connection};
use serde_json::Value;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::task::spawn_blocking;

pub(super) struct Ledger(Arc<Mutex<Connection>>);

impl super::Connectors {
    pub fn verify_request_schema(copy: &Connection) -> Result<()> {
        Ledger::migrate_schema(copy)?;
        let mut statement =
            copy.prepare("SELECT substr(result, 1, ?) FROM calls WHERE state='succeeded'")?;
        let mut rows = statement.query([MAX_FRAME + 1])?;
        while let Some(row) = rows.next()? {
            Ledger::decode_receipt(row.get_ref(0)?.as_blob()?)?;
        }
        Ok(())
    }
}

impl Ledger {
    fn decode_receipt(bytes: &[u8]) -> Result<Value> {
        ensure!(bytes.len() <= MAX_FRAME, "invalid MCP receipt");
        let result: Value = serde_json::from_slice(bytes)?;
        ensure!(result.is_object(), "invalid MCP receipt");
        Ok(result)
    }

    fn migrate_schema(db: &Connection) -> Result<()> {
        db.execute_batch("
            CREATE TABLE IF NOT EXISTS retired_chat(chat_id TEXT PRIMARY KEY,retired_at REAL NOT NULL);
            CREATE TABLE IF NOT EXISTS sequence(id INTEGER PRIMARY KEY CHECK(id=1), generation INTEGER NOT NULL);
            INSERT OR IGNORE INTO sequence VALUES(1,0);
            CREATE TABLE IF NOT EXISTS calls(
                key TEXT PRIMARY KEY, fingerprint TEXT NOT NULL,
                state TEXT NOT NULL CHECK(state IN ('unknown_effect','succeeded')),
                result BLOB
            );
        ")?;
        Ok(())
    }

    pub(super) fn open(root: &Path) -> Result<Self> {
        let (_, db) = crate::mcp_registry::open_connector_db(root, "mcp-requests.sqlite3")?;
        Self::migrate_schema(&db)?;
        Ok(Self(Arc::new(Mutex::new(db))))
    }

    pub(super) fn open_chat(&self, chat: &str) -> Result<()> {
        let db = self
            .0
            .lock()
            .map_err(|_| anyhow!("MCP storage unavailable"))?;
        let retired: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM retired_chat WHERE chat_id=?)",
            [chat],
            |row| row.get(0),
        )?;
        ensure!(!retired, "MCP chat retired");
        Ok(())
    }

    pub(super) async fn retire_chat(&self, chat: String) -> Result<()> {
        self.with(move |db| {
            db.execute(
                "INSERT OR IGNORE INTO retired_chat(chat_id,retired_at) VALUES(?,unixepoch())",
                [chat],
            )?;
            Ok(())
        })
        .await
    }

    async fn with<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let db = self.0.clone();
        spawn_blocking(move || {
            let guard = db
                .lock()
                .map_err(|_| anyhow!("MCP receipt storage unavailable"))?;
            f(&guard)
        })
        .await?
    }

    pub(super) async fn generation(&self) -> Result<u64> {
        self.with(|db| {
            Ok(db.query_row(
                "UPDATE sequence SET generation=generation+1 WHERE id=1 RETURNING generation",
                [],
                |row| row.get(0),
            )?)
        })
        .await
    }

    pub(super) async fn reserve(
        &self,
        key: String,
        fingerprint: String,
        rpc: &'static str,
    ) -> Result<Option<Value>> {
        self.with(move |db| {
            if db.execute(
                "INSERT OR IGNORE INTO calls(key,fingerprint,state) VALUES(?1,?2,'unknown_effect')",
                params![key, fingerprint],
            )? == 1
            {
                return Ok(None);
            }
            let (prior, result): (String, Option<Vec<u8>>) = db.query_row(
                "SELECT fingerprint,CASE WHEN state='succeeded' THEN substr(result,1,?2) END FROM calls WHERE key=?1",
                params![key, MAX_FRAME + 1],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if prior != fingerprint {
                return Err(err(
                    "mcp_request_conflict",
                    "MCP request_id already identifies a different invocation",
                ));
            }
            let bytes = result.ok_or_else(|| unresolved(rpc))?;
            Self::decode_receipt(&bytes).map(Some)
        })
        .await
    }

    pub(super) async fn settle(&self, key: String, result: Value) -> Result<Value> {
        self.with(move|db|{
            let encoded=serde_json::to_vec(&result)?;
            ensure!(encoded.len()<=MAX_FRAME,"MCP receipt too large");
            ensure!(db.execute("UPDATE calls SET state='succeeded', result=?2 WHERE key=?1 AND state='unknown_effect'",params![key,encoded])?==1,"MCP receipt conflict");
            Ok(result)
        }).await
    }
}

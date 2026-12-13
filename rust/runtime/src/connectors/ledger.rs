use super::{err, MAX_FRAME};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection};
use serde_json::Value;
use std::path::{Path, PathBuf};
use tokio::task::spawn_blocking;

pub(super) struct Ledger(PathBuf);

impl Ledger {
    pub(super) fn open(root: &Path) -> Result<Self> {
        let dir = root.join("extensions");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("mcp-requests.sqlite3");
        Connection::open(&path)?.execute_batch("
            CREATE TABLE IF NOT EXISTS sequence(id INTEGER PRIMARY KEY CHECK(id=1), generation INTEGER NOT NULL);
            INSERT OR IGNORE INTO sequence VALUES(1,0);
            CREATE TABLE IF NOT EXISTS calls(
                key TEXT PRIMARY KEY, fingerprint TEXT NOT NULL,
                state TEXT NOT NULL CHECK(state IN ('unknown_effect','succeeded')),
                result BLOB
            );
        ")?;
        Ok(Self(path))
    }

    async fn with<T: Send + 'static>(
        &self,
        f: impl FnOnce(Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let path = self.0.clone();
        spawn_blocking(move || f(Connection::open(path)?)).await?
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

    pub(super) async fn reserve(&self, key: String, fingerprint: String) -> Result<Option<Value>> {
        self.with(move |db| {
            if db.execute(
                "INSERT OR IGNORE INTO calls(key,fingerprint,state) VALUES(?1,?2,'unknown_effect')",
                params![key, fingerprint],
            )? == 1
            {
                return Ok(None);
            }
            let (prior, result): (String, Option<Vec<u8>>) = db.query_row(
                "SELECT fingerprint,substr(result,1,?2) FROM calls WHERE key=?1",
                params![key, MAX_FRAME + 1],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if prior != fingerprint {
                return Err(err(
                    "mcp_request_conflict",
                    "MCP request_id already identifies a different invocation",
                ));
            }
            let bytes = result.ok_or_else(|| {
                err(
                    "unknown_effect",
                    "MCP request outcome is unknown. The operation cannot be repeated.",
                )
            })?;
            ensure!(bytes.len() <= MAX_FRAME, "invalid MCP receipt");
            Ok(Some(serde_json::from_slice(&bytes)?))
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

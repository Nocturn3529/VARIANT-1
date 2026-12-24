use super::{
    digest,
    dispatch::{effectful, unresolved, Invocation},
    err, required, MAX_FRAME,
};
use crate::mcp_registry::McpRegistry;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use tokio::task::spawn_blocking;

#[derive(Clone)]
pub(super) struct DirectCall {
    registry: McpRegistry,
    chat: String,
    server: String,
    config: Value,
    request: String,
    lease: Value,
    method: String,
    fingerprint: String,
}

impl DirectCall {
    pub(super) fn new(
        registry: &McpRegistry,
        invocation: &Invocation<'_>,
        method: &str,
        params: &Value,
    ) -> Result<Self> {
        let config = invocation.config;
        let lease = invocation.lease;
        let request = invocation.request;
        let server = required(config, "id")?.to_string();
        ensure!(lease["server_id"] == server, "MCP server mismatch");
        ensure!(
            !request.trim().is_empty() && request.len() <= 4096 && !request.contains('\0'),
            "invalid MCP request identifier"
        );
        config["registry_generation"]
            .as_u64()
            .context("MCP registration is missing")?;
        let mut spec = config.clone();
        spec.as_object_mut()
            .context("invalid MCP configuration")?
            .remove("registry_generation");
        let hash = digest(json!([
            [invocation.owner, invocation.endpoint.cwd],
            spec,
            lease["kind"],
            lease["name"],
            lease["schema_digest"],
            method,
            params
        ]))?;
        Ok(Self {
            registry: registry.clone(),
            chat: invocation.endpoint.chat.to_owned(),
            server,
            config: config.clone(),
            request: request.to_owned(),
            lease: lease.clone(),
            method: method.to_owned(),
            fingerprint: format!("variant1-native-v1:{hash}"),
        })
    }

    pub(super) async fn reserve(&self) -> Result<Option<Value>> {
        let record = self.clone();
        spawn_blocking(move || {
            record
                .registry
                .write_receipt(Some(&record.config), |db| record.admit(db))
        })
        .await?
    }

    pub(super) fn receipt(&self) -> Result<Value> {
        self.registry.write_receipt(Some(&self.config), |db| {
            McpRegistry::check_owner(db, &self.chat)?;
            self.lookup(db)?.context("no matching MCP receipt")
        })
    }

    fn lookup(&self, tx: &Connection) -> Result<Option<Value>> {
        let prior: Option<(String, String, Vec<u8>)> = tx
            .query_row(
                "SELECT request_fingerprint,state,substr(CAST(result_json AS BLOB),1,?3)
             FROM mcp_request_v2 WHERE server_id=?1 AND request_id=?2",
                params![self.server, self.request, MAX_FRAME + 1],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((fingerprint, state, bytes)) = prior {
            if fingerprint != self.fingerprint {
                return Err(err(
                    "mcp_request_conflict",
                    "MCP request_id belongs to another invocation",
                ));
            }
            if state != "succeeded" {
                return Err(unresolved(&self.method));
            }
            ensure!(bytes.len() <= MAX_FRAME, "MCP receipt too large");
            let result: Value = serde_json::from_slice(&bytes)?;
            ensure!(result.is_object(), "invalid MCP receipt");
            return Ok(Some(result));
        }
        Ok(None)
    }

    fn admit(&self, tx: &Connection) -> Result<Option<Value>> {
        McpRegistry::check_owner(tx, &self.chat)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS mcp_request_v2(
            server_id TEXT NOT NULL, request_id TEXT NOT NULL, generation INTEGER NOT NULL,
            capability_revision INTEGER NOT NULL, kind TEXT NOT NULL, name TEXT NOT NULL,
            method TEXT NOT NULL, request_fingerprint TEXT NOT NULL, effectful INTEGER NOT NULL,
            state TEXT NOT NULL, result_json TEXT NOT NULL DEFAULT 'null',
            error TEXT NOT NULL DEFAULT '', created_at REAL NOT NULL, updated_at REAL NOT NULL,
            PRIMARY KEY(server_id,request_id))",
        )?;
        if let Some(prior) = self.lookup(tx)? {
            return Ok(Some(prior));
        }
        if self.method == "resources/subscribe" {
            McpRegistry::preflight_subscription(
                tx,
                &self.config,
                &self.chat,
                required(&self.lease, "name")?,
            )?;
        }
        tx.execute(
            "INSERT INTO mcp_request_v2(server_id,request_id,generation,capability_revision,
                kind,name,method,request_fingerprint,effectful,state,result_json,error,created_at,updated_at)
             VALUES(?,?,?,?,?,?,?,?,?,'dispatched','null','',unixepoch(),unixepoch())",
            params![self.server,self.request,self.lease["generation"].as_u64().context("missing lease generation")?,
                self.lease["capability_revision"].as_u64().context("missing lease revision")?,
                required(&self.lease,"kind")?,required(&self.lease,"name")?,self.method,self.fingerprint,effectful(&self.method)])?;
        Ok(None)
    }

    pub(super) async fn failed(self) -> Result<()> {
        spawn_blocking(move || {
            self.registry.write_receipt(None, |db| {
                let count = db.execute(
                    "UPDATE mcp_request_v2 SET state=CASE WHEN effectful=1 THEN 'unknown_effect' ELSE 'failed' END,
                     error='MCP invocation could not be confirmed',updated_at=unixepoch()
                     WHERE server_id=? AND request_id=? AND request_fingerprint=? AND state='dispatched'",
                    params![self.server, self.request, self.fingerprint],
                )?;
                ensure!(count == 1, "MCP receipt not committed");
                Ok(())
            })
        })
        .await?
    }

    pub(super) async fn settle(self, result: Value) -> Result<Value> {
        spawn_blocking(move ||{
            let encoded=serde_json::to_string(&result)?;
            ensure!(encoded.len()<=MAX_FRAME,"MCP receipt too large");
            self.registry.write_receipt(None, |db| {
            ensure!(db.execute("UPDATE mcp_request_v2 SET state='succeeded',result_json=?,updated_at=unixepoch()
                WHERE server_id=? AND request_id=? AND request_fingerprint=? AND state='dispatched'",
                params![encoded,self.server,self.request,self.fingerprint])?==1,"MCP receipt not committed");
            Ok(result)
            })
        }).await?
    }
}

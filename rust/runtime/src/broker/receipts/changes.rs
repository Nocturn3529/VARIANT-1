use super::{fingerprint, Receipts};
use crate::broker::changes::{TurnScope, MAX_ITEMS};
use anyhow::{ensure, Context, Result};
use rusqlite::params;
use serde_json::Value;

pub(in crate::broker) struct Receipt {
    pub id: String,
    pub call: String,
    pub execution: String,
    pub generation: u64,
    pub nested: String,
    pub capability: String,
    pub status: &'static str,
    pub metadata: Value,
}

impl Receipts {
    pub(in crate::broker) fn turn_receipts(
        &self,
        scope: &TurnScope<'_>,
    ) -> Result<(Vec<Receipt>, bool)> {
        let db = self.db.lock().ok().context("tool receipts unavailable")?;
        let mut query=db.prepare_cached(
            "SELECT a.id,a.origin,a.generation,a.capability,o.status,o.code,
               CASE WHEN o.status IS NOT NULL AND length(CAST(o.metadata AS BLOB))<=131072
                    AND a.capability IN ('apply_patch','run_command','artifacts','remote_handle_dispatch')
                    THEN o.metadata END
             FROM kernel_tool_admission a LEFT JOIN kernel_tool_outcome o USING(id)
             WHERE a.chat_id=? AND a.run_id=?
               AND (o.status IS NULL OR o.status!='ok' OR a.capability IN
                   ('apply_patch','run_command','artifacts','remote_handle_dispatch'))
             ORDER BY coalesce(o.status='unknown_effect',0) DESC, o.status IS NULL DESC, o.rowid DESC,a.id
             LIMIT ?")?;
        let mut rows = query.query(params![scope.chat, scope.run, MAX_ITEMS + 1])?;
        let mut receipts = Vec::new();
        let mut budget = 1024 * 1024;
        let mut shortened = false;
        while let Some(row) = rows.next()? {
            if receipts.len() >= MAX_ITEMS {
                shortened = true;
                break;
            }
            let id = row.get_ref(0)?.as_str()?;
            let origin = row.get_ref(1)?.as_str()?;
            ensure!(
                origin.len() <= 16384 && id.len() == 64,
                "invalid tool origin"
            );
            let origin: Value = serde_json::from_str(origin)?;
            let generation = row.get::<_, u64>(2)?;
            ensure!(
                origin["chat_id"] == scope.chat
                    && origin["run_id"] == scope.run
                    && origin["kernel_generation"]
                        .as_str()
                        .and_then(|s| s.parse::<u64>().ok())
                        == Some(generation)
                    && fingerprint(&origin)? == id,
                "unbound tool receipt"
            );
            let status = match row.get::<_, Option<String>>(4)?.as_deref() {
                Some("ok") => "ok",
                Some("failed") if row.get_ref(5)?.as_str()? == "cancelled" => "cancelled",
                Some("failed") => "error",
                None => "pending",
                _ => "unknown_effect",
            };
            let metadata = match row.get::<_, Option<String>>(6)? {
                Some(raw) if raw.len() <= budget => {
                    budget -= raw.len();
                    serde_json::from_str(&raw)?
                }
                _ => {
                    shortened |= status == "ok";
                    Value::Null
                }
            };
            let get = |key: &str| -> Result<String> {
                Ok(origin[key]
                    .as_str()
                    .filter(|s| (1..=2048).contains(&s.len()))
                    .context("missing tool origin")?
                    .into())
            };
            let capability = row.get_ref(3)?.as_str()?;
            ensure!(capability.len() <= 512, "invalid tool name");
            receipts.push(Receipt {
                id: id.into(),
                call: get("outer_tool_call_id")?,
                execution: get("cell_execution_id")?,
                nested: get("nested_call_id")?,
                generation,
                capability: capability.into(),
                status,
                metadata,
            });
        }
        Ok((receipts, shortened))
    }
}

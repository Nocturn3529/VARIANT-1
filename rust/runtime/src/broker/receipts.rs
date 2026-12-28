pub(super) mod changes;
mod children;
mod review;
mod storage;
use super::{ReceiptMetadata, ToolCall};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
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

#[derive(Clone, Copy)]
pub(super) enum WorkerAccess<'a> {
    Inspect,
    Pinned(Option<&'a str>),
    Assign(Option<&'a str>),
}

pub(super) struct Receipts {
    db: Mutex<Connection>,
    review_gate: Mutex<()>,
}

impl Receipts {
    pub(super) fn child_context(&self, chat: &str) -> Result<Option<bool>> {
        let db = self
            .db
            .lock()
            .map_err(|_| anyhow::anyhow!("receipt lock failed"))?;
        Ok(db
            .query_row(
                "SELECT COALESCE(json_type(p.identity_json,'$.child_context')='true',0)
             FROM kernel_worker_binding b LEFT JOIN kernel_worker_profile p USING(chat_id)
             WHERE b.chat_id=?",
                [chat],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub(super) fn worker_owner(
        &self,
        chat: &str,
        source: &str,
        key: &str,
        access: WorkerAccess<'_>,
        profile: &Value,
    ) -> Result<Option<String>> {
        let mut db = self
            .db
            .lock()
            .map_err(|_| anyhow::anyhow!("receipt lock failed"))?;
        let hash = fingerprint(&json!([source, key]))?;
        let identity = serde_json::to_string(profile)?;
        let parent = match access {
            WorkerAccess::Inspect => None,
            WorkerAccess::Pinned(parent) | WorkerAccess::Assign(parent) => parent,
        };
        let assigning = matches!(access, WorkerAccess::Assign(_))
            && (source == "automation" || parent.is_some());
        let tx = db.transaction_with_behavior(if assigning {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        })?;
        if assigning {
            tx.execute(
                "INSERT OR IGNORE INTO kernel_worker_binding VALUES (?,?,?)",
                params![chat, source, hash],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO kernel_worker_profile VALUES (?1,?2,?3)",
                (chat, parent.unwrap_or_default(), &identity),
            )?;
        }
        let owned: Option<bool> = tx
            .query_row(
                "SELECT source=?2 AND key_hash=?3 FROM kernel_worker_binding WHERE chat_id=?1",
                params![chat, source, hash],
                |r| r.get(0),
            )
            .optional()?;
        ensure!(
            owned != Some(false),
            "worker identity already bound to a different key"
        );
        let pinned: Option<(String, String)> = tx
            .query_row(
                "SELECT parent_chat_id,identity_json FROM kernel_worker_profile WHERE chat_id=?1",
                [chat],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let inherited = profile["legacy"]["child"]["parent_chat_id"].as_str();
        let owner = if let Some((owner, saved)) = pinned {
            ensure!(
                owned == Some(true)
                    && saved == identity
                    && (source == "automation") == owner.is_empty()
                    && parent.is_none_or(|p| p == owner)
                    && inherited.is_none_or(|p| p == owner),
                "worker profile or owner changed"
            );
            owner
        } else if matches!(access, WorkerAccess::Inspect) {
            if owned.is_none() && profile["legacy"].is_null() {
                return Ok(None);
            }
            ensure!(
                source == "automation" || inherited.is_some(),
                "worker parent unavailable"
            );
            inherited.unwrap_or_default().to_owned()
        } else if matches!(access, WorkerAccess::Pinned(_)) {
            bail!("worker requires a verified assignment")
        } else {
            bail!("child requires a verified parent assignment")
        };
        tx.commit()?;
        Ok(Some(owner))
    }

    pub(super) fn pending_chat(&self, chat: &str) -> Result<usize> {
        let db = self
            .db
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
            .db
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

    pub fn settle(&self, id: &str, reply: &Value, metadata: &ReceiptMetadata) -> Result<Value> {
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
        let written = self
            .db
            .lock()
            .map_err(|_| anyhow::anyhow!("receipt lock failed"))?
            .execute(
                "INSERT INTO kernel_tool_outcome VALUES (?,?,?,?,?,?)",
                params![id, status, code, digest, metadata.value.to_string(), now()],
            )?;
        ensure!(written == 1, "cannot record capability outcome");
        Ok(
            json!({"receipt_id":id,"status":status,"result_metadata":metadata.value,
            "terminate":status == "ok" && metadata.terminate}),
        )
    }
}

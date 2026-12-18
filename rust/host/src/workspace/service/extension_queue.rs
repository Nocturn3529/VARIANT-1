use super::{jobs, records, store, WorkService};
use crate::workspace::EXTENSION_PACKAGE_JOB;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, Row};
use serde_json::{json, Value};

const LIMIT: usize = 32;

const QUEUED: &str = "SELECT j.* FROM work_job j
    JOIN work_event e ON e.sequence=j.event_cursor AND e.aggregate_id=j.job_id
    AND e.aggregate_kind='job' AND e.aggregate_version=1 AND e.event_type='job.created'
    WHERE j.chat_id=?1 AND j.workspace_id='' AND j.goal_id='' AND j.kind=?2
    AND j.owner_kind='extension' AND j.status='queued' AND j.revision=1
    AND j.attempt=0 AND j.max_attempts=1 AND j.lease_owner='' AND j.lease_epoch=0
    AND j.lease_expires_at IS NULL AND j.started_at IS NULL AND j.completed_at IS NULL
    AND j.heartbeat_at IS NULL AND j.sync_handler=0 AND j.continuation=0
    AND j.cancel_requested=0 AND j.cancel_reason='' AND j.error=''
    AND j.result_ref='' AND j.diagnostics_ref=''
    AND length(CAST(j.input_manifest_json AS BLOB))<=65536
    AND NOT EXISTS(SELECT 1 FROM work_retired_chat WHERE chat_id=j.chat_id)
    AND NOT EXISTS(SELECT 1 FROM work_event WHERE aggregate_kind='job'
        AND aggregate_id=j.job_id AND aggregate_version>1)";

fn identifier(s: &str, extra: &[u8]) -> bool {
    s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || extra.contains(&b))
}

fn item(row: &Row<'_>, chat: &str) -> Result<Option<Value>> {
    let scope = records::normalized_scope(&json!({"chat_id":chat}))?;
    if records::object(row, "scope_json")? != scope {
        return Ok(None);
    }
    let job = records::job(row)?;
    let id = job["job_id"].as_str().context("missing job")?;
    let manifest = &job["input_manifest"];
    let (Some(package), Some(version)) = (
        manifest["package_id"].as_str(),
        manifest["version"].as_str(),
    ) else {
        return Ok(None);
    };
    let owner = if package.is_empty() { chat } else { package };
    if id.is_empty()
        || !identifier(id, b"._-")
        || !identifier(package, b"._-")
        || package.bytes().any(|c| c.is_ascii_uppercase())
        || !identifier(version, b"._-+")
        || !matches!(
            manifest["action"].as_str(),
            Some("install" | "update" | "rollback" | "promote_dev_mount")
        )
        || !manifest.as_object().is_some_and(|m| m.len() == 7)
        || manifest["schema"] != "variant1.extension-package-request.v2"
        || !manifest["activate"].is_boolean()
        || !manifest["source"].is_string()
        || manifest["chat_id"] != chat
        || job["owner"]["id"] != owner
        || job["progress"] != json!({})
        || job["artifact_refs"] != json!([])
    {
        return Ok(None);
    }
    let digest = store::fingerprint(
        "extension.queued",
        &json!({
            "job":job, "creation":row.get::<_,String>("request_fingerprint")?
        }),
    )?;
    Ok(Some(json!({
        "job_id":id,"package_id":package,"version":version,"activate":manifest["activate"],
        "action":manifest["action"],"status":"queued","digest":digest
    })))
}

fn selected(db: &Connection, chat: &str, id: Option<&str>) -> Result<Value> {
    let suffix = if id.is_some() {
        " AND j.job_id=?3"
    } else {
        " ORDER BY j.created_at,j.job_id LIMIT 129"
    };
    let mut stmt = db.prepare_cached(&format!("{QUEUED}{suffix}"))?;
    let mut rows = if let Some(id) = id {
        stmt.query(params![chat, EXTENSION_PACKAGE_JOB, id])?
    } else {
        stmt.query(params![chat, EXTENSION_PACKAGE_JOB])?
    };
    let mut items = Vec::new();
    let mut scanned = 0;
    while let Some(row) = rows.next()? {
        if scanned == 128 {
            return Ok(json!({"items":items,"more":true}));
        }
        scanned += 1;
        if let Some(value) = item(row, chat)? {
            if items.len() == LIMIT {
                return Ok(json!({"items":items,"more":true}));
            }
            items.push(value);
        }
    }
    Ok(json!({"items":items,"more":false}))
}

impl WorkService {
    pub fn queued_extensions(&self, chat: &str) -> Result<Value> {
        ensure!(!chat.is_empty(), "missing chat");
        self.access(|db| selected(db, chat, None))
    }

    pub fn cancel_queued_extension(
        &self,
        chat: &str,
        reviewed: &Value,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        let id = reviewed["job_id"].as_str().context("missing job")?;
        ensure!(!chat.is_empty() && !cancelled(), "queue review expired");
        self.reserve(|db| {
            let current = selected(db, chat, Some(id))?;
            ensure!(
                current["items"][0] == *reviewed && !cancelled(),
                "queued request changed"
            );
            let job = jobs::cancel(
                db,
                chat,
                id,
                "Cancelled before extension processing",
                &json!(1),
            )?
            .context("job unavailable")?;
            ensure!(
                job["status"] == "cancelled" && job["revision"] == 2 && !cancelled(),
                "cancellation not confirmed"
            );
            Ok(())
        })
    }
}

use super::{jobs, records, store, WorkService};
use anyhow::{ensure, Context, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::{
    task::spawn_blocking,
    time::{timeout_at, Instant},
};
use variant1_runtime::display::text;

pub fn job_metadata(job: &Value) -> Result<Value> {
    let status = job["status"].as_str().context("missing job status")?;
    records::validate_status(status)?;
    let mut progress = json!({});
    for key in ["phase", "current", "total", "percent", "message"] {
        let value = &job["progress"][key];
        match value {
            Value::String(_) => progress[key] = text(value, 500, false).into(),
            Value::Number(_) | Value::Bool(_) => progress[key] = value.clone(),
            _ => {}
        }
    }
    Ok(json!({
        "job_id":job["job_id"],"revision":job["revision"],"kind":job["kind"],
        "status":status,"owner_kind":job["owner"]["kind"],"owner_id":job["owner"]["id"],
        "owner":{"kind":job["owner"]["kind"], "id":job["owner"]["id"]},
        "progress":progress,"updated_at":job["updated_at"],
        "terminal":matches!(status,"succeeded"|"failed"|"cancelled"|"unknown_effect")
    }))
}

fn visible(assigned: &Value, caller: &Value) -> bool {
    assigned["chat_id"]
        .as_str()
        .is_some_and(|id| !id.is_empty() && caller["chat_id"] == id)
        && assigned.as_object().is_some_and(|fields| {
            fields
                .iter()
                .all(|(name, value)| value == "" || value == 0 || value == &caller[name])
        })
}

fn authorize(db: &Connection, caller: &Value, id: &str) -> Result<i64> {
    let chat = caller["chat_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("missing job owner chat")?;
    let mut statement =
        db.prepare_cached("SELECT scope_json,revision FROM work_job WHERE chat_id=? AND job_id=?")?;
    let mut rows = statement.query([chat, id])?;
    let row = rows.next()?.context("unknown work job")?;
    ensure!(visible(&records::scope(row)?, caller), "unknown work job");
    Ok(row.get("revision")?)
}

fn scoped(db: &Connection, scope: &Value, id: &str) -> Result<Value> {
    let caller = records::normalized_scope(scope)?;
    let job = store::job(db, id)?;
    ensure!(visible(&job["scope"], &caller), "unknown work job");
    Ok(job)
}

impl WorkService {
    pub fn job_cancel_control(&self, scope: &Value, args: &Value) -> bool {
        let handle = &args["handle"];
        if args["method"] != "cancel"
            || handle["service"] != "work"
            || handle["kind"] != "job"
            || handle["generation"].as_i64() != Some(1)
        {
            return false;
        }
        let (Some(id), Some(revision)) = (handle["id"].as_str(), handle["revision"].as_i64())
        else {
            return false;
        };
        if revision < 1 || id.is_empty() || id.chars().count() > 512 {
            return false;
        }
        if let Some(arguments) = args.get("arguments") {
            let Some(fields) = arguments.as_object() else {
                return false;
            };
            if fields.iter().any(|(key, value)| {
                key != "reason"
                    || !value
                        .as_str()
                        .is_some_and(|s| store::clean(s, 4000, false).is_ok())
            }) {
                return false;
            }
        }
        self.access(|db| authorize(db, &records::normalized_scope(scope)?, id))
            .is_ok_and(|current| revision <= current)
    }

    pub fn job_events(
        &self,
        scope: &Value,
        id: &str,
        after_sequence: u64,
        limit: usize,
    ) -> Result<Value> {
        let caller = records::normalized_scope(scope)?;
        let after = i64::try_from(after_sequence).unwrap_or(i64::MAX);
        self.access(|db| {
            let tx = db.transaction()?;
            authorize(&tx, &caller, id)?;
            let mut statement = tx.prepare_cached(
                "SELECT * FROM work_event WHERE aggregate_kind='job' AND aggregate_id=?
                 AND sequence>? ORDER BY sequence",
            )?;
            let mut rows = statement.query((id, after))?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                let recorded = records::scope(row)?;
                if visible(&recorded, &caller) {
                    items.push(records::event(row, recorded)?);
                    if items.len() >= limit.clamp(1, 500) {
                        break;
                    }
                }
            }
            Ok(Value::Array(items))
        })
    }

    pub fn job_status(&self, scope: &Value, id: &str) -> Result<Value> {
        self.access(|db| job_metadata(&scoped(db, scope, id)?))
    }

    pub fn job_result(&self, scope: &Value, id: &str) -> Result<Value> {
        self.access(|db| {
            let row = scoped(db, scope, id)?;
            let mut metadata = job_metadata(&row)?;
            if metadata["terminal"] == true {
                metadata["result_ref"] = row["result_ref"].clone();
                metadata["diagnostics_ref"] = row["diagnostics_ref"].clone();
                metadata["error"] = if row["error"].is_string() {
                    text(&row["error"], 2000, false).into()
                } else {
                    Value::Null
                };
            }
            Ok(metadata)
        })
    }

    pub fn cancel_scoped_job(
        &self,
        scope: &Value,
        id: &str,
        reason: &str,
        expected_revision: Option<i64>,
    ) -> Result<Value> {
        self.write(|db| {
            let row = scoped(db, scope, id)?;
            let chat = row["scope"]["chat_id"]
                .as_str()
                .context("missing job owner chat")?;
            let job = jobs::cancel(db, chat, id, reason, &json!(expected_revision))?
                .context("unknown work job")?;
            job_metadata(&job)
        })
    }

    pub async fn wait_job(&self, scope: &Value, id: &str, timeout: Duration) -> Result<Value> {
        let until = Instant::now() + timeout.min(Duration::from_secs(30));
        let mut changed = self.0.changed.subscribe();
        loop {
            let service = self.clone();
            let scope = scope.clone();
            let identity = id.to_owned();
            let status = spawn_blocking(move || {
                service.access(|db| {
                    let job = scoped(db, &scope, &identity)?;
                    let snapshot = job_metadata(&job)?;
                    if snapshot["terminal"] == false
                        && job["input_manifest"]["requires_idle_kernel"] == true
                        && job["scope"]["kernel_generation"].as_u64().is_some_and(|n| n > 0)
                    {
                        return Ok(json!({
                            "job_id": identity, "status": "deferred",
                            "message": "Finish this cell so the kernel can become idle. Check session.continuity() in a later cell."
                        }));
                    }
                    Ok(snapshot)
                })
            }).await??;
            if status["terminal"] == true
                || status["status"] == "deferred"
                || Instant::now() >= until
            {
                return Ok(status);
            }
            match timeout_at(until, changed.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => anyhow::bail!("work service stopped"),
                Err(_) => return Ok(status),
            }
        }
    }
}

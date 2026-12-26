use super::{admission::unscoped, document::Document, KIND};
use crate::workspace::{integer, records, text};
use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;

const MAX: usize = 500;

// Project only a status and completion time. Loading the library must not
// reconcile jobs, expose run output or depend on a readable history file.
pub(super) fn latest(root: &Path, tasks: &Document) -> Result<Value> {
    let history = Document::history(root)?;
    let mut newest: HashMap<&str, (f64, &str)> = HashMap::new();
    for row in history.rows().iter().rev().take(MAX) {
        let (Some(id), Some(at)) = (row["automation_id"].as_str(), row["finished_at"].as_f64())
        else {
            continue;
        };
        if at <= 0.0 || newest.get(id).is_some_and(|(previous, _)| *previous >= at) {
            continue;
        }
        let status = row["status"]
            .as_str()
            .filter(|s| {
                matches!(
                    *s,
                    "ok" | "succeeded"
                        | "skipped"
                        | "cancelled"
                        | "interrupted"
                        | "unknown_effect"
                        | "failed"
                        | "error"
                )
            })
            .unwrap_or("unknown");
        newest.insert(id, (at, status));
    }
    let mut results = json!({});
    for task in tasks.rows() {
        if let Some(id) = task["id"].as_str() {
            if let Some(&(at, status)) = newest.get(id) {
                results[id] = json!({"finished_at":at,"status":status});
            }
        }
    }
    Ok(results)
}

pub(super) fn summary(value: &Value) -> String {
    let content = text(value).split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = content.chars();
    let mut clipped: String = chars.by_ref().take(300).collect();
    if chars.next().is_some() {
        clipped.push_str("...");
    }
    clipped
}

pub(super) fn list(root: &Path, msg: &Value) -> Result<Value> {
    let history = Document::history(root)?;
    let mut id = text(&msg["id"]);
    if id.is_empty() {
        id = text(&msg["automation_id"]);
    }
    let limit = integer(&msg["limit"], 100)?.clamp(1, MAX as i64) as usize;
    let runs = history
        .rows()
        .iter()
        .rev()
        .filter(|row| row["automation_id"].is_string())
        .take(MAX)
        .collect::<Vec<_>>();
    let items = runs
        .iter()
        .filter(|row| id.is_empty() || row["automation_id"] == id)
        .take(limit)
        .collect::<Vec<_>>();
    Ok(json!({"type":"automations:history","count":runs.len(),"items":items}))
}

fn row(job: &Value) -> Value {
    let status = match job["status"].as_str() {
        Some("succeeded") if job["progress"]["status"] == "skipped" => "skipped",
        Some("succeeded") => "ok",
        Some("cancelled") => "cancelled",
        Some("unknown_effect") => "interrupted",
        _ => "error",
    };
    let message = if job["progress"]["summary"].is_string() {
        &job["progress"]["summary"]
    } else {
        &job["error"]
    };
    json!({
        "job_id":job["job_id"],"automation_id":job["owner"]["id"],"status":status,
        "started_at":job["started_at"],"finished_at":job["completed_at"],"summary":summary(message),
    })
}

pub(super) fn reconcile(root: &Path, db: &Connection, after: i64) -> Result<i64> {
    let cursor = db.query_row(
        "SELECT coalesce(max(sequence),0) FROM work_event",
        [],
        |row| row.get::<_, i64>(0),
    )?;
    if cursor <= after {
        return Ok(after);
    }
    let mut query = db.prepare_cached(
        "SELECT j.* FROM work_event e JOIN work_job j ON j.job_id=e.aggregate_id
         WHERE e.sequence>? AND e.sequence<=? AND j.event_cursor=e.sequence AND e.aggregate_kind='job'
            AND e.event_type IN ('job.succeeded','job.cancelled','job.failed','job.unknown_effect')
            AND j.kind=? AND j.owner_kind='automation' AND j.chat_id=''
            AND json_extract(j.progress_json,'$.native_automation_started')=1
         ORDER BY e.sequence DESC LIMIT ?",
    )?;
    let mut pending = Vec::new();
    let mut rows = query.query((after, cursor, KIND, MAX))?;
    while let Some(record) = rows.next()? {
        let job = records::job(record)?;
        if unscoped(&job)? {
            pending.push(row(&job));
        }
    }
    if pending.is_empty() {
        return Ok(cursor);
    }
    let mut history = Document::history(root)?;
    let mut merged = history.rows().to_vec();
    for completed in pending.into_iter().rev() {
        if !merged.iter().any(|r| r["job_id"] == completed["job_id"]) {
            merged.push(completed);
        }
    }
    if merged.len() > MAX {
        merged.sort_by(|a, b| {
            a["finished_at"]
                .as_f64()
                .unwrap_or_default()
                .total_cmp(&b["finished_at"].as_f64().unwrap_or_default())
        });
        merged.drain(..merged.len() - MAX);
    }
    if merged != history.rows() {
        *history.rows_mut() = merged;
        history.save()?;
    }
    Ok(cursor)
}

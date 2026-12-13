use super::integer;
use anyhow::{ensure, Result};
use rusqlite::{params, params_from_iter, Connection, Row, ToSql};
use serde_json::{json, Value};

pub(super) fn validate_status(state: &str) -> Result<()> {
    ensure!(
        matches!(
            state,
            "queued"
                | "leased"
                | "running"
                | "waiting"
                | "paused"
                | "succeeded"
                | "failed"
                | "cancelled"
                | "unknown_effect"
        ),
        "invalid work state"
    );
    Ok(())
}

pub(super) fn object(row: &Row<'_>, field: &str) -> Result<Value> {
    let raw = row.get_ref(field)?.as_str()?;
    if raw.is_empty() {
        return Ok(json!({}));
    }
    let value: Value = serde_json::from_str(raw)?;
    ensure!(value.is_object(), "invalid work record");
    Ok(value)
}

fn optional(row: &Row<'_>, field: &str) -> Result<Option<String>> {
    Ok(row
        .get::<_, Option<String>>(field)?
        .filter(|s| !s.is_empty()))
}

fn number(row: &Row<'_>, field: &str) -> Result<f64> {
    let n = row.get::<_, Option<f64>>(field)?.unwrap_or_default();
    ensure!(n.is_finite(), "invalid work timestamp");
    Ok(n)
}

pub(super) fn scope(row: &Row<'_>) -> Result<Value> {
    normalized_scope(&object(row, "scope_json")?)
}

pub(super) fn normalized_scope(data: &Value) -> Result<Value> {
    ensure!(data.is_null() || data.is_object(), "invalid work scope");
    let raw = data.get("scope").filter(|v| v.is_object()).unwrap_or(data);
    let mut out = json!({});
    for key in [
        "chat_id",
        "conversation_id",
        "branch_id",
        "workspace_id",
        "goal_id",
        "goal_run_id",
        "step_id",
        "worktree_id",
        "catalog_release_id",
    ] {
        let value = match &raw[key] {
            Value::Null => String::new(),
            Value::String(s) => s.trim().to_owned(),
            Value::Number(n) => n.to_string(),
            Value::Bool(v) => if *v { "True" } else { "False" }.to_owned(),
            _ => anyhow::bail!("invalid scope identifier"),
        };
        ensure!(
            value.chars().count() <= 512 && !value.contains('\0'),
            "invalid scope identifier"
        );
        out[key] = value.into();
    }
    for key in ["workspace_revision", "attempt", "kernel_generation"] {
        ensure!(
            !raw[key].is_array() && !raw[key].is_object(),
            "invalid scope count"
        );
        let n = integer(&raw[key], 0)?;
        ensure!(n >= 0, "invalid scope count");
        out[key] = n.into();
    }
    Ok(out)
}

pub(super) fn events(
    db: &Connection,
    chat: &str,
    after: i64,
    limit: usize,
) -> Result<(i64, Vec<Value>)> {
    let mut statement =
        db.prepare("SELECT * FROM work_event WHERE sequence > ? ORDER BY sequence LIMIT ?")?;
    let mut rows = statement.query(params![after, limit * 2])?;
    let mut cursor = after;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        cursor = row.get("sequence")?;
        let scope = scope(row)?;
        if !chat.is_empty() && scope["chat_id"] != "" && scope["chat_id"] != chat {
            continue;
        }
        items.push(event(row, scope)?);
        if items.len() == limit {
            break;
        }
    }
    Ok((cursor, items))
}

pub(super) fn event(row: &Row<'_>, scope: Value) -> Result<Value> {
    let mut event = json!({
        "schema": "variant1.work-event.v1",
        "event_id": row.get::<_, String>("event_id")?,
        "sequence": row.get::<_, i64>("sequence")?,
        "aggregate": {
            "kind": row.get::<_, String>("aggregate_kind")?,
            "id": row.get::<_, String>("aggregate_id")?,
            "version": row.get::<_, i64>("aggregate_version")?
        },
        "type": row.get::<_, String>("event_type")?,
        "actor": {
            "kind": row.get::<_, String>("actor_kind")?,
            "id": row.get::<_, String>("actor_id")?
        },
        "correlation_id": optional(row, "correlation_id")?,
        "causation_id": optional(row, "causation_id")?,
        "idempotency_key": optional(row, "idempotency_key")?,
        "payload_ref": optional(row, "payload_ref")?,
        "created_at": number(row, "created_at")?
    });
    event["scope"] = scope;
    event["payload"] = object(row, "payload_json")?;
    Ok(event)
}

pub(super) fn job(row: &Row<'_>) -> Result<Value> {
    let status: String = row.get("status")?;
    validate_status(&status)?;
    let refs = row.get_ref("artifact_refs_json")?.as_str()?;
    let refs: Value = if refs.is_empty() {
        json!([])
    } else {
        serde_json::from_str(refs)?
    };
    ensure!(
        refs.as_array()
            .is_some_and(|items| items.iter().all(Value::is_string)),
        "invalid job references"
    );
    let scope = scope(row)?;
    ensure!(
        scope["chat_id"] == row.get::<_, String>("chat_id")?,
        "inconsistent job owner"
    );
    let max: i64 = row.get("max_attempts")?;
    let mut job = json!({
        "schema": "variant1.work-job.v1",
        "job_id": row.get::<_, String>("job_id")?,
        "owner": {
            "kind": row.get::<_, String>("owner_kind")?,
            "id": row.get::<_, String>("owner_id")?
        },
        "kind": row.get::<_, String>("kind")?,
        "status": status,
        "priority": row.get::<_, i64>("priority")?,
        "revision": row.get::<_, i64>("revision")?,
        "lease": {
            "owner": optional(row, "lease_owner")?,
            "epoch": row.get::<_, i64>("lease_epoch")?,
            "expires_at": number(row, "lease_expires_at")?,
            "continuation": row.get::<_, bool>("continuation")?
        },
        "attempt": row.get::<_, i64>("attempt")?,
        "max_attempts": if max == 0 { 1 } else { max },
        "event_cursor": row.get::<_, i64>("event_cursor")?,
        "result_ref": optional(row, "result_ref")?,
        "diagnostics_ref": optional(row, "diagnostics_ref")?,
        "idempotency_key": optional(row, "idempotency_key")?,
        "cancel_requested": row.get::<_, bool>("cancel_requested")?,
        "cancel_reason": optional(row, "cancel_reason")?,
        "available_at": number(row, "available_at")?,
        "created_at": number(row, "created_at")?,
        "started_at": number(row, "started_at")?,
        "heartbeat_at": number(row, "heartbeat_at")?,
        "updated_at": number(row, "updated_at")?,
        "completed_at": number(row, "completed_at")?,
        "error": optional(row, "error")?
    });
    job["scope"] = scope;
    job["artifact_refs"] = refs;
    job["input_manifest"] = object(row, "input_manifest_json")?;
    job["retry_policy"] = object(row, "retry_policy_json")?;
    job["progress"] = object(row, "progress_json")?;
    Ok(job)
}

pub(super) fn jobs(
    db: &Connection,
    chat: &str,
    kind: &str,
    statuses: &[String],
    limit: usize,
) -> Result<Vec<Value>> {
    let mut sql = String::from("SELECT * FROM work_job WHERE 1");
    let mut values: Vec<&dyn ToSql> = Vec::new();
    if !chat.is_empty() {
        sql.push_str(" AND chat_id=?");
        values.push(&chat);
    }
    if kind == super::EXTENSION_PACKAGE_JOB {
        sql.push_str(" AND kind IN (?,?)");
        values.push(&kind);
        values.push(&super::NATIVE_EXTENSION_PACKAGE_JOB);
    } else if !kind.is_empty() {
        sql.push_str(" AND kind=?");
        values.push(&kind);
    }
    if !statuses.is_empty() {
        sql.push_str(" AND status IN (");
        for (index, value) in statuses.iter().enumerate() {
            sql.push_str(if index == 0 { "?" } else { ",?" });
            values.push(value);
        }
        sql.push(')');
    }
    sql.push_str(" ORDER BY updated_at DESC, priority DESC, job_id LIMIT ?");
    values.push(&limit);
    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(values))?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        items.push(job(row)?);
    }
    Ok(items)
}

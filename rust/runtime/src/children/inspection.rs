use super::{retirement, state::required};
use crate::{
    broker::worker_runtime_id,
    catalog::{collect_rows, Catalog},
    display::text,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashSet;

const MAX_REVISION: u64 = (1 << 53) - 1;

const NATIVE: &str = "SELECT c.child_id,c.child_chat_id,c.parent_chat_id,NULL parent_child_id,
    c.name,c.status,c.created_at,c.started_at,c.completed_at,c.updated_at,c.generation run_generation,
    c.job_id work_job_id,substr(json_extract(c.assignment,'$.task'),1,2000) task,
    json_extract(c.assignment,'$.model_route') model_route_json,
    nullif(json_extract(c.outcome,'$.run_id'),'') run_id,
    coalesce(json_extract(c.outcome,'$.outcome'),'{}') outcome_json,
    coalesce(json_extract(c.outcome,'$.usage'),'{}') usage_json,
    json_extract(c.outcome,'$.error') error,json_extract(c.outcome,'$.terminal_reason') terminal_reason,
    NULL cleanup,NULL last_activity,
    CASE WHEN ?2<>'' THEN substr(json_extract(c.outcome,'$.reported_text'),1,16001) END report,
    CASE WHEN ?2<>'' THEN json_array(json_extract(c.assignment,'$.cwd')) ELSE '[]' END project_roots_json,
    (j.owner_kind='child' AND j.owner_id=c.child_id AND j.kind=?4 AND j.chat_id=c.parent_chat_id
        AND json_extract(j.scope_json,'$.chat_id')=c.parent_chat_id
        AND json_extract(j.input_manifest_json,'$.child_id')=c.child_id
        AND json_extract(j.input_manifest_json,'$.generation')=c.generation
        AND json_extract(c.assignment,'$.scope.chat_id')=c.parent_chat_id
        AND json_extract(c.assignment,'$.origin.chat_id')=c.parent_chat_id) owned
    FROM runtime_child c LEFT JOIN work_job j ON j.job_id=c.job_id
    WHERE c.parent_chat_id=?1 AND (?2='' OR c.child_id=?2)
    ORDER BY c.created_at,c.child_id LIMIT ?3";

pub(crate) fn project(mut item: Value, detail: bool) -> Result<Value> {
    for (key, limit) in [
        ("task", 2000),
        ("name", 80),
        ("error", 2000),
        ("terminal_reason", 80),
        ("usage_rollup_state", 80),
        ("usage_rollup_error", 2000),
    ] {
        item[key] = text(&item[key], limit, false).into();
    }
    if let Some(cleanup) = item["cleanup"].as_object_mut() {
        if let Some(error) = cleanup.get_mut("error").filter(|v| !v.is_null()) {
            *error = text(error, 2000, false).into();
        }
    }
    let mut route = json!({});
    for key in [
        "mode",
        "model",
        "provider",
        "cloud_model",
        "adapter",
        "model_id",
        "provider_id",
    ] {
        if item["model_route"][key].is_string() {
            route[key] = text(&item["model_route"][key], 512, false).into();
        }
    }
    item["model_route"] = route;
    let mut usage = json!({});
    for key in [
        "input_tokens",
        "output_tokens",
        "total_tokens",
        "prompt_tokens",
        "completion_tokens",
        "cached_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
        "reasoning_tokens",
        "requests",
    ] {
        if let Some(count) = item["usage"][key].as_u64() {
            usage[key] = count.into();
        }
    }
    item["usage"] = usage;
    let outcome = &item["outcome"];
    let status = outcome["status"]
        .as_str()
        .filter(|s| matches!(*s, "completed" | "blocked" | "continuing"))
        .unwrap_or("unreported");
    let mut visible = json!({"schema":"variant1.child-outcome.v1","status":status,
        "basis":outcome["basis"].as_str().filter(|s| *s=="agent_report"),"independently_verified":false});
    if detail {
        if outcome["summary"].is_string() {
            visible["summary"] = text(&outcome["summary"], 4000, false).into();
        }
        let raw = item["report"].take();
        let report = crate::display::redact(raw.as_str().unwrap_or_default());
        item["report_truncated"] =
            (item["report_truncated"] == true || report.chars().nth(16000).is_some()).into();
        item["report"] = report.chars().take(16000).collect::<String>().into();
        let roots = item["project_roots"]
            .as_array()
            .context("invalid child roots")?;
        ensure!(
            roots.len() <= 256
                && roots.iter().all(|v| v
                    .as_str()
                    .is_some_and(|s| s.len() <= 16384 && !s.contains('\0'))),
            "invalid child roots"
        );
    } else {
        let entry = item.as_object_mut().context("invalid child row")?;
        entry.remove("report");
        entry.remove("project_roots");
    }
    item["outcome"] = visible;
    Ok(item)
}

fn merge_count(snapshot: &mut Value, key: &str, delta: u64) -> Result<()> {
    snapshot[key] = snapshot[key]
        .as_u64()
        .and_then(|n| n.checked_add(delta))
        .filter(|n| *n <= MAX_REVISION)
        .context("invalid child counter")?
        .into();
    Ok(())
}

pub(super) fn present(db: &Connection) -> Result<bool> {
    ensure!(
        !db.is_autocommit(),
        "child inspection requires a work snapshot"
    );
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type='table' AND name='runtime_child')",
        [],|r|r.get(0))?)
}

pub fn revision(db: &Connection, chat: &str) -> Result<u64> {
    if !present(db)? {
        return Ok(0);
    }
    retirement::active(db, chat)?;
    Ok(db.query_row("SELECT coalesce(max((SELECT max(sequence) FROM runtime_child_change s WHERE s.child_id=c.child_id)),0)
        FROM runtime_child c WHERE c.parent_chat_id=?",[chat],|r|r.get(0))?)
}

impl Catalog {
    pub fn child_inspection(
        &self,
        db: &Connection,
        chat: &str,
        child: &str,
        limit: usize,
    ) -> Result<Value> {
        let detail = !child.is_empty();
        let cap = if detail { 1 } else { limit.clamp(1, 500) };
        let native = present(db)?;
        let current = if native {
            retirement::active(db, chat)?;
            collect_rows(
                db,
                NATIVE,
                params![chat, child, cap, super::JOB_KIND],
                |mut row| {
                    ensure!(row["owned"] == 1, "child job ownership changed");
                    row.as_object_mut().unwrap().remove("owned");
                    project(row, detail)
                },
            )?
        } else {
            Vec::new()
        };
        let mut snapshot = self.legacy_children(chat, child, cap, Some(&current))?;
        ensure!(
            snapshot["revision"]
                .as_u64()
                .is_some_and(|n| n <= MAX_REVISION),
            "invalid child revision"
        );
        let Value::Array(mut children) = snapshot["children"].take() else {
            anyhow::bail!("invalid child snapshot")
        };
        if native {
            for item in &children {
                let conflict:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM runtime_child WHERE child_id=? OR child_chat_id=?)",
                    params![item["child_id"].as_str(),item["child_chat_id"].as_str()], |r|r.get(0))?;
                ensure!(!conflict, "ambiguous child owner");
            }
            let counts = db.query_row(
                "SELECT count(*),count(*) FILTER(WHERE status IN ('queued','running')),
                 count(*) FILTER(WHERE json_extract(outcome,'$.outcome.status')='blocked'),
                 coalesce(max((SELECT max(sequence) FROM runtime_child_change s WHERE s.child_id=c.child_id)),0)
                 FROM runtime_child c WHERE parent_chat_id=?",
                [chat],
                |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?]),
            )?;
            for (key, delta) in ["total", "active", "blocked", "revision"]
                .into_iter()
                .zip(counts)
            {
                merge_count(&mut snapshot, key, delta)?;
            }
            children.extend(current);
        }
        let mut ids = HashSet::new();
        let mut chats = HashSet::new();
        for row in &children {
            let id = required(row, "child_id", 512)?;
            let target = required(row, "child_chat_id", 240)?;
            let parent = required(row, "parent_chat_id", 512)?;
            ensure!(
                ids.insert(id)
                    && chats.insert(target)
                    && (!detail || child == id)
                    && target != chat
                    && target != parent
                    && worker_runtime_id("child", target)? == target
                    && (parent == chat || worker_runtime_id("child", parent)? == parent)
                    && row["run_generation"]
                        .as_u64()
                        .is_some_and(|n| (1..=MAX_REVISION).contains(&n))
                    && row["created_at"].as_f64().is_some_and(|n| n.is_finite()),
                "invalid child ownership"
            );
        }
        ensure!(!detail || children.len() == 1, "child unavailable");
        children.sort_by(|a, b| {
            a["created_at"]
                .as_f64()
                .unwrap()
                .total_cmp(&b["created_at"].as_f64().unwrap())
                .then_with(|| a["child_id"].as_str().cmp(&b["child_id"].as_str()))
        });
        children.truncate(cap);
        snapshot["truncated"] = (!detail
            && snapshot["total"].as_u64().unwrap_or_default() > children.len() as u64)
            .into();
        snapshot["children"] = children.into();
        Ok(snapshot)
    }
}

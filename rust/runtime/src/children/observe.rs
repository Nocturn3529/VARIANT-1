use super::{inspection, retirement, state};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE, Engine};
use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(super) fn capacity(db: &Connection) -> Result<Value> {
    let (admitted, active): (u64, u64) = if inspection::present(db)? {
        db.query_row(
            "SELECT COUNT(*),coalesce(sum(status='running'),0)
        FROM runtime_child WHERE status IN ('queued','running')",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
    } else {
        (0, 0)
    };
    Ok(json!({"max_depth":1,"max_admitted":16,"admitted":admitted,"active":active}))
}

fn seen(parent: &str, req: &Value) -> Result<Value> {
    let Some(encoded) = req.get("after_cursor").filter(|v| !v.is_null() && *v != "") else {
        return Ok(json!({}));
    };
    let raw = encoded
        .as_str()
        .filter(|s| s.len() <= 131072)
        .context("invalid wait cursor")?;
    let mut cursor: Value = serde_json::from_slice(&URL_SAFE.decode(raw)?)?;
    ensure!(
        cursor["parent"] == parent
            && cursor["schema"] == "variant1.child-wait-cursor.v1"
            && cursor["seen"]
                .as_object()
                .is_some_and(|map| map.len() <= 100
                    && map.iter().all(|(id, v)| id.len() <= 512
                        && v.as_str().is_some_and(
                            |s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit())
                        ))),
        "invalid wait cursor scope or shape"
    );
    Ok(cursor["seen"].take())
}

fn select(req: &Value) -> Result<Vec<(String, Option<u64>)>> {
    let targets = req["targets"]
        .as_array()
        .filter(|v| v.len() <= 100)
        .context("expected up to 100 child handles or IDs")?;
    let mut positions = BTreeMap::new();
    let mut result: Vec<(String, Option<u64>)> = vec![];
    for item in targets {
        let (id, generation) = if let Some(id) = item.as_str() {
            (id.trim(), None)
        } else {
            ensure!(
                item["service"] == "children" && item["kind"] == "child",
                "expected child handles"
            );
            let generation = item["generation"]
                .as_u64()
                .filter(|v| *v > 0)
                .context("invalid child generation")?;
            (state::required(item, "id", 512)?, Some(generation))
        };
        ensure!(!id.is_empty() && id.len() <= 512, "invalid child ID");
        let position = *positions.entry(id).or_insert(result.len());
        if position == result.len() {
            result.push((id.to_owned(), generation));
        } else if let Some(v) = generation {
            ensure!(
                result[position].1.is_none_or(|g| v == g),
                "targets disagree on child generation"
            );
            result[position].1 = Some(v);
        }
    }
    Ok(result)
}

fn partial(row: &Value) -> Value {
    let mut item = json!({});
    for name in [
        "child_id",
        "child_chat_id",
        "parent_chat_id",
        "name",
        "run_generation",
        "status",
        "deletion_state",
        "work_job_id",
        "started_at",
        "completed_at",
        "updated_at",
    ] {
        item[name] = row[name].clone();
    }
    item
}

pub(super) fn limit(action: &str, req: &Value) -> Result<usize> {
    let value = if req["limit"].is_null() {
        if action == "tree" {
            100
        } else {
            20
        }
    } else {
        req["limit"]
            .as_u64()
            .filter(|v| (1..=100).contains(v))
            .context("invalid child limit")?
    };
    Ok(value as usize)
}

pub(super) fn snapshot(db: &Connection, parent: &str, action: &str, req: &Value) -> Result<Value> {
    let native = inspection::present(db)?;
    if native {
        retirement::active(db, parent)?;
    }
    let limit = limit(action, req)?;
    let explicit = action == "wait" && !req["targets"].is_null();
    let (targets, count) = if explicit {
        let targets = select(req)?;
        ensure!(native || targets.is_empty(), "unknown child in this chat");
        let count = targets.len();
        (targets, count)
    } else if !native {
        (Vec::new(), 0)
    } else {
        let order = if action == "tree" { "ASC" } else { "DESC" };
        let mut statement=db.prepare(&format!("SELECT child_id FROM runtime_child WHERE parent_chat_id=? ORDER BY created_at {order},child_id LIMIT ?"))?;
        let targets = statement
            .query_map(rusqlite::params![parent, limit], |r| {
                Ok((r.get::<_, String>(0)?, None))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let total = db.query_row(
            "SELECT count(*) FROM runtime_child WHERE parent_chat_id=?",
            [parent],
            |r| r.get::<_, usize>(0),
        )?;
        (targets, total)
    };
    let previous = seen(parent, req)?;
    let truncated = targets.len() < count;
    let mut items = vec![];
    let mut updates = vec![];
    let mut fingerprints = json!({});
    let mut statuses = BTreeMap::<String, usize>::new();
    let mut settled = true;
    let mut remaining = 16_000;
    for (id, generation) in targets {
        let row = state::read(db, parent, &id)?;
        ensure!(
            generation.is_none_or(|n| row["run_generation"] == n),
            "stale child handle, call refresh()"
        );
        let text = row["reported_text"].as_str().unwrap_or("");
        let mut item = partial(&row);
        let terminal = state::terminal(&row);
        let attention = row["status"] == "interrupted";
        if action == "list" {
            item["reported_text"] = text.chars().take(2000).collect::<String>().into();
        } else if action == "tree" {
            item["reported_text"] = text.chars().take(500).collect::<String>().into();
            for field in ["depth", "usage", "created_at"] {
                item[field] = row[field].clone();
            }
            *statuses
                .entry(row["status"].as_str().unwrap_or("").into())
                .or_default() += 1;
        } else {
            settled &= terminal || attention;
            item["terminal"] = terminal.into();
            item["attention"] = attention.into();
            item["result_available"] = (!text.is_empty() || row["artifact_ref"] != "").into();
            let identity = json!([
                row["run_generation"],
                row["status"],
                row["result_text"],
                row["artifact_ref"],
                row["error"],
                row["terminal_reason"],
                row["outcome"].to_string(),
                attention,
                terminal
            ]);
            let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&identity)?));
            if (terminal || attention) && previous[&id] != hash {
                let shown: String = text.chars().take(remaining.min(2000)).collect();
                remaining -= shown.chars().count();
                let error = row["error"].as_str().unwrap_or("");
                updates.push(json!({"child_id":id,"parent_chat_id":parent,"run_generation":row["run_generation"],
                    "status":row["status"],"deletion_state":"","reported_text":shown,
                    "report_truncated":text.len()>shown.len(),"artifact_ref":row["artifact_ref"],"outcome":row["outcome"],
                    "terminal_reason":row["terminal_reason"],"error":error.chars().take(300).collect::<String>(),
                    "error_truncated":error.chars().count()>300,
                    "provenance":"committed_child_outcome_self_report_not_independent_verification"}));
            }
            fingerprints[&id] = hash.into();
        }
        items.push(item);
    }
    if action == "list" {
        return Ok(Value::Array(items));
    }
    if action == "tree" {
        return Ok(
            json!({"root_chat_id":parent,"capacity":capacity(db)?,"total":items.len(),
        "truncated":truncated,"statuses":statuses,"items":items}),
        );
    }
    let cursor = URL_SAFE.encode(serde_json::to_vec(
        &json!({"schema":"variant1.child-wait-cursor.v1",
        "parent":parent,"seen":fingerprints}),
    )?);
    let revision = inspection::revision(db, parent)?;
    Ok(
        json!({"schema":"variant1.child-wait.v1","parent_chat_id":parent,"items":items,"updates":updates,
        "cursor":cursor,"revision":revision,"truncated":truncated,"settled":settled,"selected_count":items.len(),
        "roster_total":count,"selection":if explicit{"explicit"}else{"newest_roster"}}),
    )
}

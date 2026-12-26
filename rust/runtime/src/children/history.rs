use super::{inspection, observe, state::required};
use crate::{broker::worker_runtime_id, catalog::Catalog};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{collections::HashSet, path::Path};

const LIMIT: usize = 500;

fn historical(db: &Connection, root: &Path, chat: &str) -> Result<(Vec<Value>, bool)> {
    let rows = Catalog::child_history(root, chat, LIMIT + 1)?;
    let mut incomplete = rows.len() > LIMIT;
    let mut conflicts = if !rows.is_empty() && inspection::present(db)? {
        Some(db.prepare(
            "SELECT EXISTS(SELECT 1 FROM runtime_child WHERE child_id=? OR child_chat_id=?)",
        )?)
    } else {
        None
    };
    let mut parents = HashSet::from([chat.to_owned()]);
    let mut children = HashSet::new();
    let mut visible = Vec::new();
    for row in rows.into_iter().take(LIMIT) {
        let id = required(&row, "child_id", 512)?;
        let target = required(&row, "child_chat_id", 240)?;
        let parent = required(&row, "parent_chat_id", 512)?;
        if !parents.contains(parent)
            || parents.contains(target)
            || row["unique_owners"] != 1
            || worker_runtime_id("child", target).is_err()
            || id.trim() != id
            || id.chars().any(char::is_control)
            || !children.insert(id.to_owned())
            || row["run_generation"].as_u64().is_none_or(|v| v == 0)
            || row["created_at"].as_f64().is_none()
        {
            incomplete = true;
            continue;
        }
        if let Some(check) = conflicts.as_mut() {
            if check.query_row(params![id, target], |r| r.get::<_, bool>(0))? {
                incomplete = true;
                continue;
            }
        }
        parents.insert(target.to_owned());
        let status = row["status"]
            .as_str()
            .filter(|s| {
                matches!(
                    *s,
                    "queued" | "running" | "interrupted" | "completed" | "failed" | "cancelled"
                )
            })
            .unwrap_or("unknown");
        visible.push(json!({"source":"legacy","read_only":true,
            "child_id":id,"child_chat_id":target,"parent_chat_id":parent,"depth":row["depth"],
            "name":row["name"],"status":status,"created_at":row["created_at"],
            "usage":row["usage"],"run_generation":row["run_generation"]}));
    }
    Ok((visible, incomplete))
}

pub fn read_history(db: &Connection, astb: &Path, req: &Value) -> Result<Value> {
    let action = required(req, "action", 64)?;
    if action == "handle_wait" {
        return super::state::handle_wait(db, req);
    }
    ensure!(
        matches!(action, "list" | "tree" | "wait"),
        "child observation required"
    );
    let parent = required(req, "parent_chat_id", 512)?;
    let mut result = observe::snapshot(db, parent, action, req)?;
    if action == "wait" && !req["targets"].is_null() {
        return Ok(result);
    }
    let (rows, incomplete) = historical(db, astb, parent)?;
    if rows.is_empty() && !incomplete {
        return Ok(result);
    }
    let count = rows.len();
    if action == "list" {
        let items = result.as_array_mut().context("invalid child list")?;
        ensure!(!items.is_empty(), "Legacy child history is read-only. Use children.tree() to review previous assignments.");
        for item in items {
            item["legacy_read_only"] = count.into();
            item["legacy_incomplete"] = incomplete.into();
        }
        return Ok(result);
    }
    result["legacy_read_only"] = count.into();
    result["legacy_incomplete"] = incomplete.into();
    if action == "wait" {
        ensure!(result["selected_count"] != 0, "Legacy child history cannot be waited on. Use children.tree() to review previous assignments.");
        return Ok(result);
    }
    let limit = observe::limit(action, req)?;
    let Value::Array(mut items) = result["items"].take() else {
        anyhow::bail!("invalid child tree")
    };
    let available = limit.saturating_sub(items.len());
    result["truncated"] = (result["truncated"] == true || incomplete || available < count).into();
    for item in rows.into_iter().take(available) {
        let key = item["status"].as_str().context("missing child status")?;
        let n = result["statuses"][key].as_u64().unwrap_or(0);
        result["statuses"][key] = (n + 1).into();
        items.push(item);
    }
    result["total"] = items.len().into();
    result["items"] = items.into();
    Ok(result)
}

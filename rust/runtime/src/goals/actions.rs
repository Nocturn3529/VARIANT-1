use super::{
    conflict, field, missing,
    model::{check_write, current, objective, Goal},
    storage::Create,
    validation, version_conflict, Result,
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

pub(super) fn control(db: &Connection, chat: &str, req: &Value, at: f64) -> Result<()> {
    let goal = current(db, chat)?
        .filter(|g| req["goal_id"] == g.id)
        .ok_or_else(|| missing("The goal is no longer current in this chat"))?;
    let value = &req["expected_version"];
    if !value.is_null() && value != "" {
        let version = value
            .as_i64()
            .or_else(|| value.as_str()?.trim().parse().ok())
            .ok_or_else(|| validation("expected_version must be an integer"))?;
        if version != goal.version {
            return Err(version_conflict());
        }
    }
    let op = req["operation"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match (op.as_str(), goal.status.as_str()) {
        ("pause", "active") => goal.transition(db, "paused", "Paused by you", "", at),
        ("resume", "paused" | "blocked" | "usage_limited") => {
            super::turns::reset(db, &goal)?;
            goal.transition(db, "active", "", "", at)?;
            super::storage::own(db, chat)
        }
        ("pause", "paused") => Ok(()),
        ("resume", "active") => super::turns::reset(db, &goal),
        ("pause", _) | ("resume", _) => Err(conflict(format!(
            "A {} goal can't be {op}d",
            goal.status.replace('_', " ")
        ))),
        ("clear", _) => goal.clear(db, at),
        ("edit", _) => goal.edit(db, objective(&req["objective"])?, at),
        _ => Err(validation("action must be pause, resume, clear or edit")),
    }
}

pub(super) fn admit(db: &Connection, chat: &str, req: &Value, at: f64) -> Result<bool> {
    let run = field(req, "run_id", 512)?;
    let submission = req["submission"]
        .as_bool()
        .ok_or_else(|| validation("submission must be a boolean"))?;
    let Some(goal) = current(db, chat)?.filter(|g| req["goal_id"] == g.id && g.status == "active")
    else {
        return Ok(false);
    };
    if goal.remaining() == Some(0) {
        goal.transition(db, "budget_limited", super::model::BUDGET_REASON, "", at)?;
        return Ok(false);
    }
    if submission != goal.pending
        || req
            .get("expected_version")
            .is_some_and(|v| v.as_i64() != Some(goal.version))
        || req
            .get("objective_revision")
            .is_some_and(|v| v.as_i64() != Some(goal.revision))
    {
        return Ok(false);
    }
    if db.execute("INSERT INTO chat_goal_turn(chat_id,goal_id,run_id,objective_revision,settled,empty_turns,failed_turns)
        VALUES(?1,?2,?3,?4,0,0,0) ON CONFLICT(chat_id,run_id) DO NOTHING",
        params![chat,goal.id,run,goal.revision])? == 0 {
        return Ok(false);
    }
    if submission {
        check_write(db.execute(
            "UPDATE chat_goal SET submission_pending=0,first_run_id=?1,version=version+1,
            updated_at=?2 WHERE goal_id=?3 AND chat_id=?4 AND version=?5 AND cleared_at IS NULL
            AND submission_pending=1 AND status='active'",
            params![run, at, goal.id, chat, goal.version],
        )?)?;
    }
    Ok(true)
}

pub(super) fn stop(db: &Connection, chat: &str, at: f64) -> Result<Value> {
    let paused = if let Some(goal) = current(db, chat)? {
        if goal.status == "active" {
            goal.transition(db, "paused", "Stopped by you", "", at)?;
            true
        } else {
            goal.status == "paused"
        }
    } else {
        false
    };
    Ok(json!({"status":if paused{"paused"}else{"inactive"}}))
}

fn validate_context(chat: &str, req: &Value) -> Result<()> {
    for key in ["origin", "scope"] {
        if let Some(context) = req.get(key) {
            if !context.is_object()
                || context.get("chat_id").is_some_and(|v| v != chat)
                || context.get("run_id").is_some_and(|v| v != &req["run_id"])
            {
                return Err(conflict(
                    "Goal invocation does not belong to this chat turn",
                ));
            }
            if let Some(generation) = context.get("kernel_generation") {
                let value = generation
                    .as_u64()
                    .or_else(|| generation.as_str()?.parse().ok());
                if value.is_none() || value != req["generation"].as_u64() {
                    return Err(conflict(
                        "Goal invocation belongs to another kernel generation",
                    ));
                }
            }
        }
    }
    Ok(())
}

fn observed(req: &Value) -> Result<(&str, i64)> {
    let binding = &req["binding"];
    let id = binding["goal_id"]
        .as_str()
        .ok_or_else(|| validation("Invalid goal binding"))?;
    let revision = binding["objective_revision"]
        .as_i64()
        .filter(|rev| if id.is_empty() { *rev == 0 } else { *rev > 0 })
        .ok_or_else(|| conflict("The goal objective changed since this model request"))?;
    Ok((id, revision))
}

fn update(db: &Connection, goal: &Goal, req: &Value, run: &str, at: f64) -> Result<()> {
    let status = req["arguments"]["status"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let reason = match status.as_str() {
        "complete" => "",
        "blocked" => "Reported blocked by the model",
        "paused" => "Paused at your request",
        _ => return Err(validation("status must be complete, blocked or paused")),
    };
    let (id, revision) = observed(req)?;
    if id != goal.id {
        return Err(conflict(
            "This turn belongs to an earlier goal; the current goal was not changed",
        ));
    }
    goal.check_revision(revision)?;
    if !(goal.status == "active" || goal.status == "budget_limited" && status == "complete") {
        return Err(conflict(format!(
            "The goal is {}; it can't become {status}",
            goal.status.replace('_', " ")
        )));
    }
    goal.transition(db, &status, reason, run, at)
}

pub(super) fn tool(
    db: &Connection,
    chat: &str,
    req: &Value,
    action: &str,
    at: f64,
    continuing: bool,
) -> Result<Value> {
    validate_context(chat, req)?;
    if action == "get_goal" {
        return Ok(match current(db, chat)? {
            Some(goal) => {
                json!({"goal":goal.view(at,continuing),"remaining_tokens":goal.remaining()})
            }
            None => json!({"goal":null}),
        });
    }
    let run = field(req, "run_id", 512)?;
    if action == "create_goal" {
        let (expected, revision) = observed(req)?;
        if let Some(goal) = current(db, chat)?.filter(|g| g.id == expected) {
            goal.check_revision(revision)?;
        }
        Create {
            input: &req["arguments"],
            request: "",
            expected: Some(expected),
            replace: false,
            creator: Some(run),
        }
        .insert(db, chat, at)?;
    } else {
        let goal = current(db, chat)?.ok_or_else(|| missing("This chat has no goal"))?;
        update(db, &goal, req, run, at)?;
    }
    let goal = current(db, chat)?.ok_or_else(|| missing("This chat has no goal"))?;
    if action == "create_goal" {
        return Ok(json!({"goal":goal.view(at,false)}));
    }
    Ok(
        json!({"goal":goal.view(at,continuing),"tokens_used":goal.used,"token_budget":goal.budget,"time_used_s":goal.time_used(at)}),
    )
}

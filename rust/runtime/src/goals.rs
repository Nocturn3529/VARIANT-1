mod actions;
mod broker;
mod model;
mod prompts;
mod storage;
mod turns;
mod usage;

use anyhow::{anyhow, Result};
use model::{current, Goal};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    fmt,
    time::{SystemTime, UNIX_EPOCH},
};

pub use broker::register;
pub use prompts::{
    budget_reached_note, continuation_prompt, current_objective_note, objective_changed_note,
    CONTINUATION_DISPLAY,
};
pub use usage::{goal_tokens, GoalRequestUsage};

#[derive(Debug)]
struct GoalError {
    code: &'static str,
    message: String,
}

impl fmt::Display for GoalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for GoalError {}

pub fn error_code(error: &anyhow::Error) -> Option<&'static str> {
    error.downcast_ref::<GoalError>().map(|error| error.code)
}

fn validation(message: impl Into<String>) -> anyhow::Error {
    anyhow!(GoalError {
        code: "GoalValidationError",
        message: message.into()
    })
}

fn conflict(message: impl Into<String>) -> anyhow::Error {
    anyhow!(GoalError {
        code: "GoalConflict",
        message: message.into()
    })
}

fn missing(message: impl Into<String>) -> anyhow::Error {
    anyhow!(GoalError {
        code: "GoalNotFound",
        message: message.into()
    })
}

fn version_conflict() -> anyhow::Error {
    anyhow!(GoalError {
        code: "GoalVersionConflict",
        message: "The goal changed; refresh before trying again".into()
    })
}

fn field<'a>(req: &'a Value, key: &str, max: usize) -> Result<&'a str> {
    req[key]
        .as_str()
        .filter(|v| !v.trim().is_empty() && !v.contains('\0') && v.chars().count() <= max)
        .ok_or_else(|| validation(format!("Invalid goal {key}")))
}

fn completion(db: &Connection, chat: &str, run: &str, at: f64) -> Result<Value> {
    if run.is_empty() {
        return Ok(Value::Null);
    }
    let goal = db
        .query_row(
            "SELECT * FROM chat_goal WHERE chat_id=?1 AND completed_run_id=?2 AND status='complete'
        ORDER BY completed_at DESC LIMIT 1",
            params![chat, run],
            Goal::decode,
        )
        .optional()?;
    Ok(match goal {
        Some(g) => {
            json!({"event":"achieved","goal_id":g.id,"tokens_used":g.used,"time_used_s":g.time_used(at)})
        }
        None => Value::Null,
    })
}

pub fn apply(db: &Connection, req: &Value) -> Result<Value> {
    let action = field(req, "action", 64)?;
    storage::install(db, matches!(action, "migrate" | "startup"))?;
    let at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
    match action {
        "migrate" => return Ok(json!(storage::migrate(db, at)?)),
        "startup" => return Ok(json!(storage::startup(db, at)?)),
        "active_chat_ids" => {
            let mut statement=db.prepare("SELECT chat_id FROM chat_goal WHERE status='active' AND cleared_at IS NULL ORDER BY updated_at")?;
            let ids = statement
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            return Ok(json!(ids));
        }
        _ => (),
    }
    let chat = field(req, "chat_id", 512)?;
    let continuing = req["continuing"] == true;
    match action {
        "current" => (),
        "prepare" => return turns::prepare(db, chat, req, at),
        "turn_finished" | "launch_failed" => turns::finish(db, chat, req, at)?,
        "binding" => {
            let goal = current(db, chat)?;
            let id = goal.as_ref().map(|g| g.id.as_str()).unwrap_or_default();
            let revision = goal.as_ref().map(|g| g.revision).unwrap_or_default();
            let active = goal.as_ref().is_some_and(|g| g.status == "active");
            return Ok(
                json!({"goal_id":id,"objective_revision":revision,"attributed_id":if active{id}else{""}}),
            );
        }
        "get_goal" | "create_goal" | "update_goal" => {
            return actions::tool(db, chat, req, action, at, continuing)
        }
        "submit" => storage::submit(db, chat, req, at)?,
        "control" => actions::control(db, chat, req, at)?,
        "admit" => return Ok(json!(actions::admit(db, chat, req, at)?)),
        "pause_for_stop" => return actions::stop(db, chat, at),
        "chargeable" => {
            return Ok(json!(current(db, chat)?
                .is_some_and(|g| req["goal_id"] == g.id
                    && matches!(g.status.as_str(), "active" | "budget_limited"))))
        }
        "charge" => return usage::charge(db, chat, req, at),
        "completion_event" => {
            return completion(db, chat, req["run_id"].as_str().unwrap_or_default(), at)
        }
        "delete_chat" => {
            db.execute(
                "INSERT OR IGNORE INTO chat_goal_tombstone(chat_id,retired_at) VALUES(?,?)",
                params![chat, at],
            )?;
            db.execute(
                "DELETE FROM native_goal_activation WHERE chat_id=?1",
                [chat],
            )?;
            db.execute("DELETE FROM chat_goal_turn WHERE chat_id=?1", [chat])?;
            db.execute("DELETE FROM chat_goal_usage WHERE chat_id=?1", [chat])?;
            db.execute("DELETE FROM chat_goal WHERE chat_id=?1", [chat])?;
            return Ok(Value::Null);
        }
        _ => return Err(validation("Unknown goal action")),
    }
    Ok(current(db, chat)?.map_or(Value::Null, |goal| goal.view(at, continuing)))
}

use super::{
    conflict, field,
    model::{by_id, check_write, BUDGET_REASON, CORRECTION_REASON},
    validation, Result,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const MAX_RECEIPT: i64 = 1_000_000_000_000;

fn count(value: &Value) -> i64 {
    match value {
        Value::Number(n) => n.as_f64().unwrap_or_default() as i64,
        Value::String(s) => s.trim().parse::<i64>().unwrap_or_default(),
        _ => 0,
    }
    .clamp(0, MAX_RECEIPT)
}

fn uncached(usage: &Value) -> Option<i64> {
    if !usage["uncached_input_tokens"].is_null() {
        return Some(count(&usage["uncached_input_tokens"]));
    }
    (!usage["input_tokens"].is_null())
        .then(|| (count(&usage["input_tokens"]) - count(&usage["cached_input_tokens"])).max(0))
}

pub fn goal_tokens(usage: &Value) -> i64 {
    uncached(usage).unwrap_or_default() + count(&usage["output_tokens"])
}

#[derive(Default, Clone)]
pub struct GoalRequestUsage {
    input: Option<i64>,
    output: Option<i64>,
    charged: i64,
    finalized: bool,
}

impl GoalRequestUsage {
    pub fn observe_partial(&mut self, usage: &Value) {
        if !self.finalized {
            if !usage["uncached_input_tokens"].is_null() {
                self.input = Some(count(&usage["uncached_input_tokens"]));
            }
            if !usage["output_tokens"].is_null() {
                self.output = Some(count(&usage["output_tokens"]));
            }
        }
    }

    pub fn total(&self) -> i64 {
        self.input.unwrap_or_default() + self.output.unwrap_or_default()
    }

    pub fn settle(&mut self, usage: Option<&Value>) -> i64 {
        if let Some(sample) = usage {
            let reported = sample.get("reported_fields").unwrap_or(sample);
            let includes = |key: &str| match reported {
                Value::Array(fields) => fields.iter().any(|k| k == key),
                Value::Object(fields) => fields.contains_key(key),
                _ => false,
            };
            let output =
                (!sample["output_tokens"].is_null()).then(|| count(&sample["output_tokens"]));
            for (field, key, value) in [
                (&mut self.input, "input_tokens", uncached(sample)),
                (&mut self.output, "output_tokens", output),
            ] {
                if let Some(value) = value {
                    if includes(key) || field.is_none() || value != 0 {
                        *field = Some(value);
                    }
                }
            }
            self.finalized = true;
        } else if self.finalized {
            return 0;
        }
        let total = self.total();
        let delta = total - self.charged;
        self.charged = total;
        delta
    }
}

pub(super) fn charge(db: &Connection, chat: &str, req: &Value, at: f64) -> Result<Value> {
    let id = field(req, "goal_id", 512)?;
    let key = format!(
        "{:x}",
        Sha256::digest(field(req, "usage_key", 4096)?.as_bytes())
    );
    let delta = req["delta"]
        .as_i64()
        .ok_or_else(|| validation("delta must be an integer"))?;
    let none = json!({"goal":null,"reached":false});
    let prior: Option<(String, String, i64)> = db
        .query_row(
            "SELECT chat_id,goal_id,delta FROM chat_goal_usage WHERE usage_key=?1",
            [&key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some(goal) = by_id(db, chat, id)? else {
        return Ok(none);
    };
    if let Some((owner, prior_id, amount)) = prior {
        if owner != chat || prior_id != id || amount != delta {
            return Err(conflict(
                "This usage_key already settled a different goal charge",
            ));
        }
        return if amount == 0 {
            Ok(none)
        } else {
            Ok(json!({"goal":goal.view(at,false),"reached":false}))
        };
    }
    let used = goal
        .used
        .checked_add(delta)
        .ok_or_else(|| validation("Goal token count out of range"))?
        .max(0);
    let reached =
        !goal.cleared && goal.status == "active" && goal.budget.is_some_and(|limit| used >= limit);
    let corrected = !goal.cleared
        && goal.status == "budget_limited"
        && goal.budget.is_some_and(|limit| used < limit);
    let change = if reached {
        Some(("budget_limited", BUDGET_REASON))
    } else if corrected {
        Some(("paused", CORRECTION_REASON))
    } else {
        None
    };
    db.execute(
        "INSERT INTO chat_goal_usage(usage_key,chat_id,goal_id,delta,applied_at)
                VALUES(?1,?2,?3,?4,?5)",
        params![key, chat, id, delta, at],
    )?;
    if delta == 0 {
        return Ok(none);
    }
    let rows = if let Some((status, reason)) = change {
        db.execute("UPDATE chat_goal SET tokens_used=?1,status=?2,status_reason=?3,time_used_s=time_used_s+?4,
            active_since=NULL,updated_at=?5,version=version+1
            WHERE goal_id=?6 AND chat_id=?7 AND cleared_at IS NULL AND version=?8",
            params![used,status,reason,goal.elapsed(at),at,id,chat,goal.version])?
    } else {
        db.execute(
            "UPDATE chat_goal SET tokens_used=?1,updated_at=?2,version=version+1
            WHERE goal_id=?3 AND chat_id=?4 AND version=?5",
            params![used, at, id, chat, goal.version],
        )?
    };
    check_write(rows)?;
    let updated = by_id(db, chat, id)?.map(|g| g.view(at, false));
    Ok(json!({"goal":updated,"reached":reached}))
}

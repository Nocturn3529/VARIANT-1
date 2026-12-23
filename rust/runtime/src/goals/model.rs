use super::{conflict, validation, Result};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde_json::{json, Value};

pub(super) const BUDGET_REASON: &str = "Token budget reached";
pub(super) const CORRECTION_REASON: &str =
    "Provider usage was corrected below the budget; resume when ready";

pub(super) struct Goal {
    pub id: String,
    pub chat: String,
    pub request: String,
    pub objective: String,
    pub revision: i64,
    pub status: String,
    pub budget: Option<i64>,
    pub used: i64,
    seconds: f64,
    since: Option<f64>,
    reason: String,
    pub pending: bool,
    created: f64,
    updated: f64,
    completed: Option<f64>,
    completed_run: String,
    pub version: i64,
    pub cleared: bool,
}

impl Goal {
    pub fn decode(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("goal_id")?,
            chat: row.get("chat_id")?,
            request: row.get("request_id")?,
            objective: row.get("objective")?,
            revision: row.get("objective_revision")?,
            status: row.get("status")?,
            budget: row.get("token_budget")?,
            used: row.get("tokens_used")?,
            seconds: row.get("time_used_s")?,
            since: row.get("active_since")?,
            reason: row.get("status_reason")?,
            pending: row.get("submission_pending")?,
            created: row.get("created_at")?,
            updated: row.get("updated_at")?,
            completed: row.get("completed_at")?,
            completed_run: row.get("completed_run_id")?,
            version: row.get("version")?,
            cleared: row.get::<_, Option<f64>>("cleared_at")?.is_some(),
        })
    }

    pub fn elapsed(&self, at: f64) -> f64 {
        match self.since {
            Some(since) if self.status == "active" && since != 0.0 => (at - since).max(0.0),
            _ => 0.0,
        }
    }

    pub fn time_used(&self, at: f64) -> f64 {
        let value = self.seconds + self.elapsed(at);
        format!("{value:.3}").parse().unwrap_or(value)
    }

    pub fn remaining(&self) -> Option<i64> {
        self.budget
            .map(|limit| limit.saturating_sub(self.used).max(0))
    }

    pub fn view(&self, at: f64, continuing: bool) -> Value {
        json!({
            "goal_id":self.id,"session_id":self.chat,"request_id":self.request,
            "objective":self.objective,"status":self.status,"token_budget":self.budget,
            "tokens_used":self.used,"time_used_s":self.time_used(at),"status_reason":self.reason,
            "continuing":continuing,"submission_pending":self.pending,"created_at":self.created,
            "updated_at":self.updated,"completed_at":self.completed,
            "completed_run_id":(!self.completed_run.is_empty()).then_some(&self.completed_run),
            "version":self.version
        })
    }

    pub fn check_revision(&self, expected: i64) -> Result<()> {
        if self.revision != expected {
            return Err(conflict(
                "The goal objective changed since this model request",
            ));
        }
        Ok(())
    }

    pub fn clear(&self, db: &Connection, at: f64) -> Result<()> {
        let written = db.execute(
            "UPDATE chat_goal SET cleared_at=?1,updated_at=?1,version=version+1,
             time_used_s=time_used_s+?2,active_since=NULL
             WHERE goal_id=?3 AND chat_id=?4 AND cleared_at IS NULL AND version=?5",
            params![at, self.elapsed(at), self.id, self.chat, self.version],
        )?;
        check_write(written)
    }

    pub fn transition(
        &self,
        db: &Connection,
        status: &str,
        reason: &str,
        run: &str,
        at: f64,
    ) -> Result<()> {
        let (status, reason) = if status == "active" && self.remaining() == Some(0) {
            ("budget_limited", BUDGET_REASON)
        } else {
            (status, reason)
        };
        if self.status == status {
            return Ok(());
        }
        let completed = status == "complete";
        let run = if completed {
            run.chars().take(160).collect::<String>()
        } else {
            String::new()
        };
        let written = db.execute(
            "UPDATE chat_goal SET status=?1,status_reason=?2,time_used_s=time_used_s+?3,
             active_since=?4,completed_at=?5,completed_run_id=?6,updated_at=?7,version=version+1
             WHERE goal_id=?8 AND chat_id=?9 AND cleared_at IS NULL AND version=?10",
            params![
                status,
                reason.chars().take(500).collect::<String>(),
                self.elapsed(at),
                (status == "active").then_some(at),
                completed.then_some(at),
                run,
                at,
                self.id,
                self.chat,
                self.version
            ],
        )?;
        check_write(written)
    }

    pub fn edit(&self, db: &Connection, objective: &str, at: f64) -> Result<()> {
        if self.status == "complete" {
            return Err(conflict(
                "A completed goal can't be edited; set a new goal instead",
            ));
        }
        let written = db.execute(
            "UPDATE chat_goal SET objective=?1,objective_revision=objective_revision+?2,
             updated_at=?3,version=version+1
             WHERE goal_id=?4 AND chat_id=?5 AND cleared_at IS NULL AND version=?6",
            params![
                objective,
                objective != self.objective,
                at,
                self.id,
                self.chat,
                self.version
            ],
        )?;
        check_write(written)
    }
}

pub(super) fn check_write(written: usize) -> Result<()> {
    if written != 1 {
        return Err(super::version_conflict());
    }
    Ok(())
}

pub(super) fn current(db: &Connection, chat: &str) -> Result<Option<Goal>> {
    Ok(db
        .query_row(
            "SELECT * FROM chat_goal WHERE chat_id=?1 AND cleared_at IS NULL",
            [chat],
            Goal::decode,
        )
        .optional()?)
}

pub(super) fn by_id(db: &Connection, chat: &str, id: &str) -> Result<Option<Goal>> {
    Ok(db
        .query_row(
            "SELECT * FROM chat_goal WHERE chat_id=?1 AND goal_id=?2",
            params![chat, id],
            Goal::decode,
        )
        .optional()?)
}

pub(super) fn objective(value: &Value) -> Result<&str> {
    let text = value
        .as_str()
        .unwrap_or_default()
        .trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c));
    if text.is_empty() {
        return Err(validation("A goal needs an objective"));
    }
    if text.chars().count() > 32_000 {
        return Err(validation(
            "A goal objective is limited to 32000 characters",
        ));
    }
    Ok(text)
}

pub(super) fn budget(value: &Value) -> Result<Option<i64>> {
    if value.is_null() || value == "" {
        return Ok(None);
    }
    let number = match value {
        Value::String(s) => s.trim().parse::<i64>().ok(),
        Value::Number(n) if n.is_f64() => n
            .as_f64()
            .filter(|v| v.fract() == 0.0 && *v < i64::MAX as f64)
            .map(|v| v as i64),
        _ => value.as_i64(),
    };
    number
        .filter(|n| *n > 0 && (*n as f64) as i128 == i128::from(*n))
        .map(Some)
        .ok_or_else(|| validation("token_budget must be a positive integer"))
}

use super::{
    conflict, missing,
    model::{budget, current, objective},
    validation, Result,
};
use crate::execution_store::new_execution_id;
use anyhow::ensure;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

fn column(db: &Connection, table: &str, name: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)",
        [table, name],
        |r| r.get(0),
    )?)
}

pub(super) fn install(db: &Connection, backfill: bool) -> Result<()> {
    ensure!(
        !db.is_autocommit(),
        "goal changes require the work transaction"
    );
    db.execute_batch(include_str!("schema.sql"))?;
    let mut upgrade = backfill;
    for (key, definition) in [
        ("submitted_objective", "TEXT NOT NULL DEFAULT ''"),
        ("first_run_id", "TEXT NOT NULL DEFAULT ''"),
        ("objective_revision", "INTEGER NOT NULL DEFAULT 1"),
    ] {
        if !column(db, "chat_goal", key)? {
            db.execute(
                &format!("ALTER TABLE chat_goal ADD COLUMN {key} {definition}"),
                [],
            )?;
            upgrade = true;
        }
    }
    if upgrade {
        db.execute(
            "UPDATE chat_goal SET submitted_objective=objective WHERE submitted_objective=''",
            [],
        )?;
    }
    Ok(())
}

pub(super) fn migrate(db: &Connection, at: f64) -> Result<usize> {
    let pending: bool = db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM work_schema_migration WHERE version=6)
       AND EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='workflow_goal')",
        [],
        |r| r.get(0),
    )?;
    if !pending {
        return Ok(0);
    }
    let created = if column(db, "workflow_goal", "created_at")? {
        "created_at"
    } else {
        "updated_at"
    };
    let completed = if column(db, "workflow_goal", "completed_at")? {
        "completed_at"
    } else {
        "updated_at"
    };
    let count=db.execute(&format!(
       "WITH candidates AS (
            SELECT *, row_number() OVER (PARTITION BY owner_chat_id
                ORDER BY (status='succeeded'), updated_at DESC, goal_id DESC) AS choice
            FROM workflow_goal w WHERE owner_chat_id<>'' AND status NOT IN ('failed','cancelled','archived')
            AND CASE WHEN json_valid(completion_policy_json)
                THEN json_extract(completion_policy_json,'$.entrypoint')='composer_goal' ELSE 0 END
            AND NOT EXISTS(SELECT 1 FROM chat_goal g WHERE g.chat_id=w.owner_chat_id)
        ) INSERT INTO chat_goal(goal_id,chat_id,request_id,objective,submitted_objective,
            status,status_reason,submission_pending,created_at,updated_at,completed_at)
        SELECT goal_id,owner_chat_id,
            COALESCE(NULLIF(json_extract(completion_policy_json,'$.submission_request_id'),''),'legacy:'||goal_id),
            objective,objective,CASE WHEN status='succeeded' THEN 'complete' ELSE 'paused' END,
            CASE WHEN status='succeeded' THEN '' ELSE 'Carried over from the previous goal engine; resume to continue' END,
            0,{created},?1,CASE WHEN status='succeeded' THEN {completed} END FROM candidates WHERE choice=1"
    ), [at])?;
    db.execute(
        "INSERT INTO work_schema_migration(version,applied_at,description)
        VALUES(6,?1,'Carry legacy composer goals into chat goals')",
        [at],
    )?;
    Ok(count)
}

pub(super) fn startup(db: &Connection, at: f64) -> Result<usize> {
    migrate(db, at)?;
    let count = db.execute(
        "UPDATE chat_goal SET status='paused',status_reason=?1,updated_at=?2,version=version+1,
            time_used_s=time_used_s+CASE WHEN active_since>0 THEN max(0,?2-active_since) ELSE 0 END,
            active_since=NULL
         WHERE status='active' AND cleared_at IS NULL
         AND NOT EXISTS(SELECT 1 FROM chat_goal_tombstone t WHERE t.chat_id=chat_goal.chat_id)",
        params![
            "Paused after restart. Check the last turn before resuming.",
            at
        ],
    )?;
    db.execute("DELETE FROM native_goal_activation", [])?;
    Ok(count)
}

pub(super) fn own(db: &Connection, chat: &str) -> Result<()> {
    db.execute(
        "INSERT INTO native_goal_activation(chat_id,goal_id,active_since)
         SELECT chat_id,goal_id,active_since FROM chat_goal
         WHERE chat_id=? AND status='active' AND cleared_at IS NULL
         ON CONFLICT(chat_id) DO UPDATE SET goal_id=excluded.goal_id,active_since=excluded.active_since",
        [chat],
    )?;
    Ok(())
}

pub(super) struct Create<'a> {
    pub input: &'a Value,
    pub request: &'a str,
    pub expected: Option<&'a str>,
    pub replace: bool,
    pub creator: Option<&'a str>,
}

impl Create<'_> {
    pub fn insert(&self, db: &Connection, chat: &str, at: f64) -> Result<()> {
        let objective = objective(&self.input["objective"])?;
        let budget = budget(&self.input["token_budget"])?;
        let request: String = self.request.chars().take(512).collect();
        if !request.is_empty() {
            let prior: Option<(String, Option<i64>)> = db
                .query_row(
                    "SELECT coalesce(nullif(submitted_objective,''),objective),token_budget
                 FROM chat_goal WHERE chat_id=?1 AND request_id=?2",
                    params![chat, request],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((original, limit)) = prior {
                if original != objective || budget != limit {
                    return Err(conflict("This request_id already set a different goal"));
                }
                return Ok(());
            }
        }
        let goal = current(db, chat)?;
        if self.replace && self.expected.is_none_or(str::is_empty) {
            return Err(conflict("Confirm the current goal before replacing it"));
        }
        if let Some(expected) = self.expected {
            if goal.as_ref().map(|g| g.id.as_str()).unwrap_or_default() != expected {
                if goal.is_none() && !expected.is_empty() {
                    return Err(missing("The confirmed goal is no longer current"));
                }
                return Err(conflict(
                    "The current goal changed; confirm the replacement again",
                ));
            }
        }
        let id = new_execution_id("goal")?;
        if let Some(goal) = goal {
            if goal.status != "complete" && !self.replace {
                return Err(conflict("This chat already has an unfinished goal"));
            }
            goal.clear(db, at)?;
        }
        db.execute("INSERT INTO chat_goal(goal_id,chat_id,request_id,objective,status,token_budget,
                    active_since,submission_pending,created_at,updated_at,submitted_objective,first_run_id)
                    VALUES(?1,?2,?3,?4,'active',?5,?6,?7,?6,?6,?4,?8)",
                    params![id,chat,request,objective,budget,at,self.creator.is_none(),self.creator.unwrap_or_default()])?;
        own(db, chat)
    }
}

pub(super) fn submit(db: &Connection, chat: &str, req: &Value, at: f64) -> Result<()> {
    let request = req["request_id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| validation("request_id is required"))?;
    let replace = req["replace"] == true;
    Create {
        input: req,
        request,
        replace,
        expected: replace.then(|| req["expected_goal_id"].as_str().unwrap_or_default()),
        creator: None,
    }
    .insert(db, chat, at)
}

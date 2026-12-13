use super::{
    continuation_prompt, field,
    model::{current, Goal, BUDGET_REASON},
    Result, CONTINUATION_DISPLAY,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

pub(super) fn prepare(db: &Connection, chat: &str, req: &Value, at: f64) -> Result<Value> {
    let Some(goal) = current(db, chat)? else {
        return Ok(Value::Null);
    };
    if goal.status != "active"
        || req
            .get("expected_goal_id")
            .is_some_and(|v| v != "" && v != &goal.id)
    {
        return Ok(Value::Null);
    }
    if goal.remaining() == Some(0) {
        goal.transition(db, "budget_limited", BUDGET_REASON, "", at)?;
        return Ok(Value::Null);
    }
    let (source, display) = if goal.pending {
        ("goal:submit", goal.objective.as_str())
    } else {
        ("goal:continue", CONTINUATION_DISPLAY)
    };
    let view = goal.view(at, false);
    let text = continuation_prompt(&view, goal.pending)?;
    Ok(
        json!({"goal":view,"goal_id":goal.id,"submission":goal.pending,"source":source,"display":display,
        "text":text,"binding":{"goal_id":goal.id,"objective_revision":goal.revision,"attributed_id":goal.id}}),
    )
}

fn streaks(db: &Connection, goal: &Goal) -> Result<(i64, i64)> {
    Ok(db
        .query_row(
            "SELECT empty_turns,failed_turns FROM chat_goal_turn
        WHERE goal_id=?1 AND objective_revision=?2 AND settled=1 ORDER BY ordinal DESC LIMIT 1",
            params![goal.id, goal.revision],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .unwrap_or_default())
}

pub(super) fn reset(db: &Connection, goal: &Goal) -> Result<()> {
    if goal.status != "active" {
        db.execute(
            "UPDATE chat_goal_turn SET settled=1 WHERE goal_id=?1 AND settled=0",
            [&goal.id],
        )?;
    }
    db.execute("UPDATE chat_goal_turn SET empty_turns=0,failed_turns=0 WHERE ordinal=(
        SELECT ordinal FROM chat_goal_turn WHERE goal_id=?1 AND objective_revision=?2 AND settled=1 ORDER BY ordinal DESC LIMIT 1)",
        params![goal.id,goal.revision])?;
    Ok(())
}

fn failure(req: &Value, meta: &Value) -> bool {
    req["error"] == true
        || meta["_terminal_status"] == "error"
        || meta["_terminal_stop_reason"] == "error"
        || matches!(
            meta["_terminal_reason"].as_str(),
            Some(
                "provider_error"
                    | "model_step_error"
                    | "harness_error"
                    | "host_preflight_error"
                    | "transport_disconnected"
            )
        )
}

fn next_counts(req: &Value, run: &str, prior: (i64, i64)) -> (i64, i64) {
    let receipt = &req["receipt"];
    let receipt = if receipt.get("run_id").is_some_and(|r| r != run) {
        &Value::Null
    } else {
        receipt
    };
    let tools = receipt["tool_calls"].as_u64().unwrap_or_default();
    let empty = req["source"] == "goal:continue"
        && req["metadata"]["_terminal_reply_empty"] == true
        && tools == 0;
    let failed = receipt["tool_results_by_status"]
        .as_object()
        .is_some_and(|statuses| {
            !statuses.is_empty()
                && !["ok", "success", "succeeded", "completed"]
                    .iter()
                    .any(|key| statuses.contains_key(*key))
        });
    (
        if empty { prior.0.saturating_add(1) } else { 0 },
        if failed { prior.1.saturating_add(1) } else { 0 },
    )
}

pub(super) fn finish(db: &Connection, chat: &str, req: &Value, at: f64) -> Result<()> {
    let Some(goal) = current(db, chat)?.filter(|g| {
        g.status == "active"
            && req["goal_id"] == g.id
            && req["objective_revision"].as_i64() == Some(g.revision)
    }) else {
        return Ok(());
    };
    if req["action"] == "launch_failed" {
        if req
            .get("expected_version")
            .is_some_and(|v| v.as_i64() != Some(goal.version))
        {
            return Ok(());
        }
        return goal.transition(db, "blocked", "Goal turn could not start", "", at);
    }
    let run = field(req, "run_id", 512)?;
    let meta = &req["metadata"];
    let cancelled = req["cancelled"] == true || meta["_terminal_status"] == "cancelled";
    let error = failure(req, meta);
    let prior = streaks(db, &goal)?;
    let (empty, failed) = if cancelled || error {
        prior
    } else {
        next_counts(req, run, prior)
    };
    let recorded=db.execute("INSERT INTO chat_goal_turn(chat_id,goal_id,run_id,objective_revision,empty_turns,failed_turns)
        VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(chat_id,run_id) DO UPDATE SET
        settled=1,empty_turns=excluded.empty_turns,failed_turns=excluded.failed_turns
        WHERE settled=0 AND goal_id=excluded.goal_id AND objective_revision=excluded.objective_revision",
        params![chat,goal.id,run,goal.revision,empty,failed])?;
    if recorded == 0 || cancelled {
        return Ok(());
    }
    let (status, reason) = if error {
        if meta["_provider_failure_kind"] == "quota" {
            ("usage_limited", "The model provider reported a usage limit")
        } else {
            ("blocked", "The last goal turn ended with an error")
        }
    } else if empty >= 3 {
        ("blocked", "Three goal turns in a row produced no output")
    } else if failed >= 3 {
        ("blocked", "Execution failed in three goal turns in a row")
    } else {
        return Ok(());
    };
    goal.transition(db, status, reason, "", at)
}

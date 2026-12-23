use super::Native;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashSet;
use tokio::task::spawn_blocking;
use variant1_host::workspace::{JobContext, JobOutcome, WorkService};
use variant1_runtime::coding::{CodingRuntime, CODING_CHECK_JOB};

pub(super) fn start(work: &WorkService, coding: &CodingRuntime) -> Result<()> {
    let coding = coding.clone();
    work.register_job_handler(CODING_CHECK_JOB, 1, move |ctx| execute(ctx, coding.clone()))
}

pub(super) struct Health {
    runtime: CodingRuntime,
    startup: Value,
}

impl Health {
    pub(super) fn deferred(runtime: CodingRuntime) -> Self {
        Self {
            runtime,
            startup: json!({"snapshot":"startup","status":"paused","trial_profile":true}),
        }
    }

    pub(super) fn capture(runtime: CodingRuntime, startup: &Value) -> Self {
        let report = runtime.health().unwrap_or(Value::Null);
        let errors = startup["errors"].as_array().map(Vec::len);
        let ready = report["status"] == "ok" && errors == Some(0);
        Self {
            runtime,
            startup: json!({
                "snapshot":"startup",
                "status":if ready {"ok"} else {"degraded"},
                "git_available":report["git_available"].as_bool(),
                "repositories":report["repositories"].as_u64(),
                "worktrees":report["worktrees"].as_u64(),
                "orphaned_worktrees":report["orphaned_worktrees"].as_u64(),
                "worktrees_reconciled":startup["worktrees_reconciled"].as_u64(),
                "checks_reconciled":startup["checks_reconciled"].as_u64(),
                "reconciliation_errors":errors,
            }),
        }
    }

    fn status(&self) -> Value {
        let mut result = self.startup.clone();
        let recipes = self.runtime.recipes();
        if recipes.is_err() {
            result["status"] = "degraded".into();
        }
        result["ready"] = (result["status"] == "ok").into();
        result["registered_recipes"] = recipes.map_or(0, |items| items.len()).into();
        result
    }
}

impl Native {
    pub fn coding_status(&self) -> Value {
        self.coding.status()
    }
}

fn validate(coding: &CodingRuntime, job: &Value) -> Result<()> {
    let manifest = &job["input_manifest"];
    let id = manifest["review_id"]
        .as_str()
        .filter(|s| !s.is_empty() && s.trim() == *s && s.len() <= 512 && !s.contains('\0'))
        .context("invalid review id")?;
    let scope = &job["scope"];
    let owner = &job["owner"];
    ensure!(
        job["kind"] == CODING_CHECK_JOB
            && manifest.as_object().is_some_and(|fields| fields.len() == 2)
            && match owner["kind"].as_str() {
                Some("chat") => scope["chat_id"]
                    .as_str()
                    .is_some_and(|chat| !chat.is_empty() && owner["id"] == chat),
                Some("review") => owner["id"] == id,
                _ => false,
            },
        "invalid coding job owner or manifest"
    );
    let recipes = coding.recipes()?;
    let mut registered: HashSet<_> = recipes.iter().filter_map(|r| r["name"].as_str()).collect();
    let names = manifest["recipes"].as_array().context("missing recipes")?;
    ensure!(
        !names.is_empty()
            && names
                .iter()
                .all(|name| name.as_str().is_some_and(|v| registered.remove(v))),
        "expected unique, registered recipes"
    );
    let mut exact = scope.clone();
    exact
        .as_object_mut()
        .context("missing coding scope")?
        .retain(|_, value| *value != "" && *value != 0);
    let review = coding.review(id, scope)?;
    ensure!(
        review["scope"] == exact
            && review["worktree_id"] == exact["worktree_id"]
            && matches!(review["state"].as_str(), Some("open" | "approved")),
        "coding review owner or state changed"
    );
    coding.assert_current(id, scope)?;
    Ok(())
}

fn unchanged(original: &Value, current: &Value) -> bool {
    [
        "job_id",
        "kind",
        "attempt",
        "owner",
        "scope",
        "input_manifest",
    ]
    .iter()
    .all(|key| original[key] == current[key])
}

fn unknown() -> JobOutcome {
    JobOutcome::UnknownEffect(
        "Coding check completion was not confirmed. Inspect the review before retrying.".into(),
    )
}

async fn current(ctx: &JobContext) -> Result<Value, JobOutcome> {
    let Ok(job) = ctx.current().await else {
        return Err(JobOutcome::Failed(
            "The coding check lease expired before dispatch.".into(),
        ));
    };
    if !unchanged(ctx.job(), &job) {
        return Err(JobOutcome::Failed(
            "The coding request changed before dispatch.".into(),
        ));
    }
    if ctx.cancellation_requested() || job["cancel_requested"] == true {
        return Err(JobOutcome::Cancelled);
    }
    Ok(job)
}

async fn execute(ctx: JobContext, coding: CodingRuntime) -> JobOutcome {
    if ctx.job()["attempt"] != 1 {
        return unknown();
    }
    let job = match current(&ctx).await {
        Ok(job) => job,
        Err(outcome) => return outcome,
    };
    let validation = coding.clone();
    if !matches!(
        spawn_blocking(move || validate(&validation, &job)).await,
        Ok(Ok(()))
    ) {
        return JobOutcome::Failed(
            "Coding checks require the current review, its exact scope and registered recipes."
                .into(),
        );
    }
    let job = match current(&ctx).await {
        Ok(job) => job,
        Err(outcome) => return outcome,
    };
    spawn_blocking(move || {
        if ctx.cancellation_requested() {
            return JobOutcome::Cancelled;
        }
        let reply = coding.run_check_job(&job["input_manifest"], &job["scope"], &|| {
            ctx.cancellation_requested()
        });
        match reply {
            Ok(result) if result["status"] == "unknown_effect" => unknown(),
            Ok(result) if result["status"] == "cancelled" || ctx.cancellation_requested() => {
                JobOutcome::Cancelled
            }
            Ok(result)
                if result["status"].is_null()
                    && result["result_ref"].is_string()
                    && result["progress"]["passed"].is_boolean() =>
            {
                JobOutcome::Succeeded(result)
            }
            _ => unknown(),
        }
    })
    .await
    .unwrap_or_else(|_| unknown())
}

#[cfg(test)]
#[path = "coding_tests.rs"]
mod tests;

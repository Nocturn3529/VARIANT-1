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

impl Native {
    pub fn coding_status(&self) -> Value {
        match self.coding.recipes() {
            Ok(recipes) => json!({"ready":true,"registered_recipes":recipes.len()}),
            Err(_) => json!({"ready":false,"registered_recipes":0}),
        }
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

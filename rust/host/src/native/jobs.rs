use super::field;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::spawn_blocking;
use variant1_host::workspace::{JobOutcome, WorkService};
use variant1_runtime::artifact_tools::publication;
use variant1_runtime::bridge::Cancellation;
use variant1_runtime::broker::{ToolCall, ToolRegistry};
use variant1_runtime::kernel::KernelManager;

pub(super) fn start(work: &WorkService, kernels: &KernelManager) -> Result<()> {
    let artifacts = kernels.artifacts()?;
    work.register_job_handler(publication::JOB_KIND, 2, move |ctx| {
        let store = artifacts.clone();
        async move {
            let runtime = tokio::runtime::Handle::current();
            let render = spawn_blocking(move || {
                let evidence = publication::render(
                    &store,
                    ctx.job(),
                    &|| ctx.cancellation_requested(),
                    &|event| runtime.block_on(ctx.progress(event)),
                );
                if ctx.cancellation_requested() {
                    return JobOutcome::Cancelled;
                }
                match evidence {
                    Ok(evidence) => JobOutcome::Commit(Box::new(move |db, job, append| {
                        publication::complete(db, &store, job, &evidence, append)
                    })),
                    Err(_) => {
                        JobOutcome::Failed("Artifact rendering failed before publication.".into())
                    }
                }
            })
            .await;
            render.unwrap_or_else(|_| {
                JobOutcome::UnknownEffect("The rendering worker exited unexpectedly.".into())
            })
        }
    })
}

pub(super) fn register(registry: &mut ToolRegistry, work: WorkService) -> Result<()> {
    let writer = work.clone();
    registry.artifact_work(Arc::new(move |request| writer.artifact(request)));
    let jobs = work.clone();
    registry.artifact_jobs(Arc::new(move |request| jobs.enqueue(request)));
    let reader = work.clone();
    registry.register_handles(
        "work",
        move |call, cancel| Box::pin(handle(reader.clone(), call, cancel)),
        move |call| work.job_cancel_control(&call.owner["scope"], &call.args),
    )
}

fn validate(call: &ToolCall) -> Result<()> {
    let request = &call.args;
    let h = &request["handle"];
    ensure!(
        request.as_object().is_some_and(|args| args.len() == 3)
            && h.as_object().is_some_and(|o| o.len() == 5)
            && h["kind"] == "job"
            && h["service"] == "work"
            && h["generation"] == 1
            && h["revision"].as_i64().is_some_and(|v| v >= 1)
            && h["id"]
                .as_str()
                .is_some_and(|id| !id.trim().is_empty() && id.trim() == id && id.len() <= 512)
            && call.owner["scope"]["chat_id"] == call.chat_id,
        "invalid work job handle"
    );
    let permitted: &[&str] = match field(request, "method") {
        "refresh" => &[],
        "cancel" => &["reason"],
        "wait" => &["timeout_s"],
        "events" => &["after_sequence", "limit"],
        _ => bail!("unknown job handle method"),
    };
    ensure!(
        request["arguments"]
            .as_object()
            .is_some_and(|args| args.keys().all(|key| permitted.contains(&key.as_str()))),
        "invalid job method arguments"
    );
    Ok(())
}

async fn handle(work: WorkService, call: ToolCall, cancel: Cancellation) -> Result<Value> {
    validate(&call)?;
    let scope = &call.owner["scope"];
    let request = &call.args;
    let id = field(&request["handle"], "id");
    let supplied = request["handle"]["revision"]
        .as_i64()
        .context("invalid revision")?;
    let method = field(request, "method");
    let args = &request["arguments"];
    let reader = work.clone();
    let owner = scope.clone();
    let key = id.to_owned();
    let mut job = spawn_blocking(move || reader.job_status(&owner, &key)).await??;
    let revision = job["revision"].as_i64().context("missing job revision")?;
    ensure!(!cancel.is_cancelled(), "job request cancelled");
    ensure!(
        method == "refresh" || supplied == revision || (method == "cancel" && supplied <= revision),
        "stale work.job handle, call refresh()"
    );
    match method {
        "wait" => {
            let seconds = args
                .get("timeout_s")
                .map_or(Some(30.), Value::as_f64)
                .filter(|v| v.is_finite())
                .context("invalid wait timeout")?
                .clamp(0., 30.);
            if seconds > 0. && job["terminal"] != true {
                job = tokio::select! {
                    _=cancel.cancelled()=>bail!("job wait cancelled"),
                    state=work.wait_job(scope,id,Duration::from_secs_f64(seconds))=>state?,
                };
                if job["status"] == "deferred" {
                    return Ok(job);
                }
            }
        }
        "events" => {
            let limit = args
                .get("limit")
                .map_or(Some(100), Value::as_u64)
                .context("invalid event limit")?
                .clamp(1, 500) as usize;
            let after = args
                .get("after_sequence")
                .map_or(Some(0), Value::as_u64)
                .context("invalid event cursor")?;
            let owner = scope.clone();
            let key = id.to_owned();
            return spawn_blocking(move || work.job_events(&owner, &key, after, limit)).await?;
        }
        "cancel" => {
            let reason = args
                .get("reason")
                .map_or(Some("cancelled_from_kernel"), Value::as_str)
                .filter(|s| s.chars().count() <= 4000)
                .context("invalid cancellation reason")?
                .to_owned();
            let owner = scope.clone();
            let key = id.to_owned();
            job = spawn_blocking(move || {
                ensure!(!cancel.is_cancelled(), "job request cancelled");
                work.cancel_scoped_job(&owner, &key, &reason, Some(revision))
            })
            .await??;
        }
        "refresh" => {}
        _ => bail!("unknown job method"),
    }
    call.set_receipt_metadata(
        json!({"job_id":id,"status":job["status"],"revision":job["revision"]}),
    )?;
    publication::job_handle(&job, &call.dispatch)
}

use super::{field, send, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Semaphore;
use variant1_host::workspace::WorkReader;

mod attachment;
mod benchmark;
mod doctor;
mod hardware;
mod http;
pub(super) use http::history;
mod install;
mod inventory;
mod launch;
mod management;
mod operations;
mod performance;
mod prewarm;
pub(super) use prewarm::PrewarmReview;
mod probe;
mod queued;
pub(super) use queued::QueuedRecipeReview;
mod runtime;

pub(super) struct Inference {
    profile: PathBuf,
    work: WorkReader,
    slots: Arc<Semaphore>,
    gateway: http::Gateway,
    hardware: hardware::Sampler,
    writer: management::Writer,
    reports: probe::Reports,
    launches: launch::Launches,
    benchmarks: benchmark::Benchmarks,
}

impl Inference {
    pub(super) async fn stop(&self) {
        self.benchmarks.stop().await;
        self.gateway.stop();
    }

    pub(super) fn new(profile: &Path) -> Self {
        Self {
            profile: profile.to_owned(),
            work: WorkReader::from_profile(profile),
            slots: Arc::new(Semaphore::new(2)),
            gateway: http::Gateway::open(),
            hardware: hardware::Sampler::default(),
            writer: management::Writer::default(),
            reports: probe::Reports::default(),
            launches: launch::Launches::default(),
            benchmarks: benchmark::Benchmarks::default(),
        }
    }

    async fn install_jobs(&self) -> Result<Value> {
        use variant1_host::workspace::WorkService;
        let mut jobs = vec![];
        for kind in [WorkService::PYTHON_INSTALL, WorkService::RUNTIME_INSTALL] {
            let result = self
                .work
                .handle(
                    &json!({"type":"work:jobs","kind":kind,"limit":30}),
                    "",
                    None,
                )
                .await
                .context("missing work reader")?;
            jobs.extend(
                result["jobs"]
                    .as_array()
                    .context("invalid work snapshot")?
                    .iter()
                    .map(install_job),
            );
        }
        jobs.sort_by(|a, b| {
            b["created_at"]
                .as_f64()
                .unwrap_or_default()
                .total_cmp(&a["created_at"].as_f64().unwrap_or_default())
        });
        jobs.truncate(30);
        Ok(Value::Array(jobs))
    }

    async fn inspect(&self, msg: &Value, engine: Value, host: &Arc<Native>) -> Result<Value> {
        let kind = field(msg, "type");
        let (runtime_id, findings_only) = if kind == "inference:doctor" {
            ensure!(
                msg["runtime_id"].is_null() || msg["runtime_id"].is_string(),
                "invalid runtime"
            );
            let runtime = field(msg, "runtime_id").to_ascii_lowercase();
            ensure!(
                matches!(
                    runtime.as_str(),
                    "" | "llamacpp" | "vllm" | "sglang" | "mlx" | "openai_compatible"
                ),
                "invalid runtime"
            );
            let brief = match msg.get("findings_only") {
                None => false,
                Some(value) => value.as_bool().context("invalid findings_only")?,
            };
            (runtime, brief)
        } else {
            (String::new(), false)
        };
        if kind == "inference:logs" {
            let limit = &msg["limit"];
            ensure!(
                limit.is_null() || limit.is_i64() || field(msg, "limit").parse::<i64>().is_ok(),
                "invalid log limit"
            );
            let count = limit
                .as_i64()
                .or_else(|| field(msg, "limit").parse().ok())
                .unwrap_or(200)
                .clamp(1, 500);
            return self.launches.logs(count as usize);
        }
        let permit = self.slots.clone().try_acquire_owned()?;
        let jobs = if matches!(
            kind,
            "inference:install:jobs" | "inference:platform:get" | "inference:operations"
        ) {
            self.install_jobs().await?
        } else {
            Value::Null
        };
        let profile = self.profile.clone();
        let kind = kind.to_owned();
        let local = host.telemetry.local.clone();
        let owner = host.clone();
        let benchmarks = self.benchmarks.results.clone();
        let (mut page, _permit) = tokio::task::spawn_blocking(move || -> Result<_> {
            let profile = profile.canonicalize()?;
            let mut page = match kind.as_str() {
                "inference:install:jobs" => json!({"type":kind,"items":jobs}),
                "inference:recipes" => inventory::recipes(&profile)?,
                "inference:nodes" => inventory::nodes(&profile)?,
                "inference:benchmarks" => benchmarks.snapshot(&profile)?,
                "inference:doctor" => {
                    runtime::doctor(&profile, &runtime_id, &engine, &owner.catalog, findings_only)?
                }
                "inference:platform:get" => {
                    let local = runtime::status(&profile, &engine)?;
                    let configured = !field(&engine, "model").is_empty();
                    json!({"type":"inference:platform","targets":runtime::targets(&local),
                        "install_jobs":jobs,"local_runtime":local,
                        "recipes":inventory::recipes(&profile)?,"nodes":inventory::nodes(&profile)?,
                        "benchmarks":benchmarks.snapshot(&profile)?,
                        "gateway":{"enabled":configured,"base_path":"/v1","models_path":"/v1/models",
                        "chat_path":"/v1/chat/completions","follows_active_runtime":configured}})
                }
                "inference:operations" => {
                    let mut page = operations::snapshot(&profile, local.snapshot(&engine))?;
                    page["runtime"] = inventory::process();
                    page["install_jobs"] = jobs;
                    let mut results = benchmarks.snapshot(&profile)?;
                    page["benchmark_job"] = results["job"].take();
                    page["benchmark_recommendations"] = results["recommendations"].take();
                    page
                }
                _ => anyhow::bail!("unsupported inspection"),
            };
            page["read_only"] = true.into();
            Ok((page, permit))
        })
        .await??;
        self.reports.project(&mut page);
        if page["type"] == "inference:operations" {
            self.hardware.project(&mut page);
            if let Some((cloud, models)) = host.telemetry.operations().await {
                page["cloud_usage"] = cloud;
                page["model_usage"] = models;
            }
        }
        Ok(page)
    }
}

fn now() -> Result<f64> {
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs_f64())
}

fn install_job(job: &Value) -> Value {
    let plan = &job["input_manifest"];
    let progress = &job["progress"];
    let status = match field(job, "status") {
        "succeeded" => "done",
        "failed" | "unknown_effect" => "error",
        other => other,
    };
    let step = field(progress, "step");
    let operation = field(plan, "operation");
    let mut title = status.to_owned();
    if let Some(first) = title.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    let property = |key: &str| {
        progress[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| field(plan, key))
    };
    let number = |key: &str| progress[key].as_u64().unwrap_or_default();
    let error = !field(job, "error").is_empty() || !field(progress, "error").is_empty();
    let mut row = json!({"id":field(job,"job_id"),"runtime_id":field(plan,"runtime_id"),
        "operation":if operation.is_empty() {"install"} else {operation},
        "target_id":field(plan,"target_id"),"target_label":field(plan,"target_label"),
        "status":status,"progress":if status=="done" && number("progress")==0 {100} else {number("progress").min(100)},
        "step":if step.is_empty() {&title} else {step},"logs":progress["logs"].as_array().into_iter().flatten().take(26).filter_map(Value::as_str).filter(|s|matches!(*s,"Checking llama.cpp release"|"Downloading llama.cpp"|"Unpacking runtime"|"Verifying llama-server"|"Publishing runtime"|"Activating runtime"|"Installed")).collect::<Vec<_>>(),
        "error":if error {"Installation failed. See local logs."} else {""},
        "backend":property("backend"),"tag":property("tag"),"done_bytes":number("done_bytes"),
        "total_bytes":number("total_bytes"),"created_at":job["created_at"],
        "started_at":job["started_at"].as_f64().unwrap_or_default(),
        "finished_at":job["completed_at"].as_f64().unwrap_or_default()});
    if job["status"] == "unknown_effect" {
        let notice = "The previous runtime change is unconfirmed. Check the installation before trying again.";
        row["outcome_unconfirmed"] = true.into();
        row["step"] = notice.into();
        row["error"] = notice.into();
    }
    row
}

impl Native {
    pub(super) fn start_local_telemetry(self: &Arc<Self>) {
        let owner = Arc::downgrade(self);
        let mut changes = self.telemetry.local.changes();
        let mut stopping = self.stopping.subscribe();
        tokio::spawn(async move {
            while !*stopping.borrow() {
                tokio::select! {
                    _ = stopping.changed() => break,
                    result = changes.changed() => if result.is_err(){break}
                }
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                changes.borrow_and_update();
                let Some(host) = owner.upgrade() else { break };
                let targets = host
                    .listeners
                    .lock()
                    .unwrap()
                    .values()
                    .filter(|l| l.pinned.is_none() && l.local_telemetry)
                    .map(|l| l.out.clone())
                    .collect::<Vec<_>>();
                if !targets.is_empty() {
                    let frame = host.telemetry.local.snapshot(&host.catalog.local.status());
                    for out in targets {
                        let _ = out.try_send(frame.clone());
                    }
                }
            }
        });
    }

    pub(super) async fn inference_request(
        self: &Arc<Self>,
        peer: &mut Peer,
        msg: &Value,
    ) -> Result<()> {
        let kind = field(msg, "type");
        if kind == "inference:recipe:cancel-queued" {
            return self.cancel_queued_recipe(peer, msg).await;
        }
        if kind == "inference:recipes"
            || kind.starts_with("inference:recipe:")
            || kind.starts_with("inference:runtime:")
        {
            peer.queued_recipe_review = None;
            if queued::marked(msg) {
                return send(&peer.out, queued::refusal(msg)).await;
            }
        }
        if kind.starts_with("inference:attachment:") {
            return self.attachment_request(peer, msg).await;
        }
        let mut reply = if peer.pinned.is_some() {
            json!({"type":"error","error":"main_deck_required"})
        } else {
            match kind {
                "doctor:run" => doctor::run(self).await,
                "local:prewarm:set" => return self.set_local_prewarm(peer, msg).await,
                "inference:install" | "inference:install:cancel" => {
                    return self.install_request(peer, msg).await
                }
                "inference:node:probe" => return self.probe(peer, msg).await,
                "inference:benchmark:start" | "inference:benchmark:cancel" => {
                    return self.benchmark(peer, msg).await
                }
                "inference:recipe:launch"
                | "inference:recipe:cancel"
                | "inference:runtime:evict"
                | "inference:runtime:restart" => return self.launch_request(peer, msg).await,
                "inference:recipe:save"
                | "inference:recipe:remove"
                | "inference:node:save"
                | "inference:node:remove"
                | "inference:node:recipe:import" => return self.change_inventory(peer, msg).await,
                "hardware:telemetry" => self.hardware_telemetry().await?,
                "inference:telemetry" => {
                    if let Some(listener) = self.listeners.lock().unwrap().get_mut(&peer.id) {
                        listener.local_telemetry = true;
                    }
                    self.telemetry.local.snapshot(&self.catalog.local.status())
                }
                "inference:platform:get"
                | "inference:doctor"
                | "inference:operations"
                | "inference:install:jobs"
                | "inference:logs"
                | "inference:recipes"
                | "inference:nodes"
                | "inference:benchmarks" => {
                    let engine = if matches!(
                        kind,
                        "inference:operations" | "inference:platform:get" | "inference:doctor"
                    ) {
                        self.runtime_status()
                    } else {
                        Value::Null
                    };
                    self.inference
                        .inspect(msg, engine, self)
                        .await
                        .unwrap_or_else(|_| {
                            json!({
                                "type":"error","error":format!("handler_failed:{kind}")
                            })
                        })
                }
                _ => json!({"type":"error","error":"inference_operation_unavailable"}),
            }
        };
        if matches!(
            field(&reply, "type"),
            "inference:recipes" | "inference:operations" | "inference:platform"
        ) && self.describe_launches(peer, msg, &mut reply).await.is_err()
        {
            reply = json!({"type":"error","error":"inference_operation_unavailable"});
        }
        if reply["type"] != "inference:telemetry" && msg["request_id"].is_string() {
            reply["request_id"] = field(msg, "request_id")
                .chars()
                .take(512)
                .collect::<String>()
                .into();
        }
        if let Some(jobs) = reply
            .get("install_jobs")
            .or_else(|| (kind == "inference:install:jobs").then_some(&reply["items"]))
            .and_then(Value::as_array)
        {
            for job in jobs {
                self.watch_install(peer, job)
            }
        }
        send(&peer.out, reply).await
    }
}

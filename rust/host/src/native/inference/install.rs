use super::{field, install_job, send, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::{sync::watch, task::spawn_blocking};
use variant1_host::{
    installer::{self, Plan},
    workspace::{JobContext, JobOutcome, WorkService},
};
use variant1_runtime::bridge::Cancellation;

const SCHEMA: &str = "variant1.native.llamacpp.install.v1";
const STEP: Duration = Duration::from_millis(250);

struct Stop(Cancellation);
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

fn plan(job: &Value) -> Result<Plan> {
    let manifest = &job["input_manifest"];
    let binding = &manifest["binding"];
    let backend = field(manifest, "backend");
    let plan = Plan::resolve(backend)?;
    ensure!(
        job["kind"] == WorkService::RUNTIME_INSTALL
            && job["owner"]["kind"] == "inference_runtime"
            && job["owner"]["id"] == WorkService::INSTALL_TARGET
            && job["scope"]["chat_id"] == ""
            && job["max_attempts"] == 1
            && manifest["schema"] == SCHEMA
            && manifest["source"] == "user"
            && manifest["target_id"] == WorkService::INSTALL_TARGET
            && manifest["tag"] == installer::tag()
            && manifest["runtime_id"] == "llamacpp"
            && manifest["backend"] == plan.backend()
            && manifest["release_hash"] == plan.identity()
            && binding["settings"].as_str().is_some_and(|s| s.len() == 64)
            && binding["instance"].is_string()
            && matches!(
                manifest["operation"].as_str(),
                Some("install" | "update" | "repair")
            ),
        "unsupported runtime request"
    );
    Ok(plan)
}

fn checked(job: &Value) -> Result<Plan> {
    ensure!(
        job["attempt"] == 1 && job["cancel_requested"] == false && job["status"] == "running",
        "inactive installation"
    );
    plan(job)
}

fn running(item: &Value) -> bool {
    matches!(
        field(item, "status"),
        "queued" | "leased" | "running" | "waiting"
    )
}

impl Native {
    pub(in crate::native) fn register_installs(self: &Arc<Self>) -> Result<()> {
        let host = Arc::downgrade(self);
        self.work.register_job_handler_if(
            WorkService::RUNTIME_INSTALL,
            1,
            Some(Arc::new(|job| plan(job).is_ok())),
            move |ctx| {
                let host = host.upgrade();
                async move {
                    let Some(host) = host else {
                        return JobOutcome::Cancelled;
                    };
                    let stop = Stop(Cancellation::default());
                    let ctx = Arc::new(ctx);
                    let task = host.run_install(ctx.clone(), stop.0.clone());
                    tokio::pin!(task);
                    let result = tokio::select! {
                        biased;
                        _=ctx.cancelled()=>{stop.0.cancel();task.await}
                        result=&mut task=>result,
                    };
                    match result {
                        Ok(value) => JobOutcome::Confirmed(value),
                        Err(_) if ctx.cancellation_requested() => JobOutcome::Cancelled,
                        Err(_) => JobOutcome::Failed(
                            "Unable to install and activate the verified llama.cpp runtime."
                                .to_owned(),
                        ),
                    }
                }
            },
        )
    }

    fn install_instance(&self) -> Result<String> {
        let engine = self.catalog.local.status();
        ensure!(
            engine["managed"] == true && engine["switching"] != true,
            "local runtime unavailable"
        );
        let instance = field(&engine, "instance_id");
        ensure!(
            engine["ready"] != true || !instance.is_empty(),
            "unknown local runtime"
        );
        Ok(instance.to_owned())
    }

    async fn run_install(
        self: &Arc<Self>,
        ctx: Arc<JobContext>,
        cancel: Cancellation,
    ) -> Result<Value> {
        let job = ctx.current().await?;
        let plan = checked(&job)?;
        let binding = &job["input_manifest"]["binding"];
        let host = self.clone();
        let setting = spawn_blocking(move || host.catalog.install_binding()).await??;
        ensure!(
            setting == binding["settings"] && self.install_instance()? == binding["instance"],
            "runtime selection changed"
        );
        let (updates, mut events) = watch::channel(Value::Null);
        let task = plan.install(
            &self.inference.profile,
            job["input_manifest"]["operation"] == "repair",
            cancel.clone(),
            updates,
        );
        tokio::pin!(task);
        let mut timer = tokio::time::interval(STEP);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let installed = loop {
            tokio::select! {
                biased;
                done=&mut task=>break done?,
                _=timer.tick()=>{
                    if events.has_changed().unwrap_or(false){
                        let event=events.borrow_and_update().clone();
                        ctx.progress(&event).await?;
                    }
                }
            }
        };
        checked(&ctx.current().await?)?;
        let mut logs = events
            .borrow()
            .get("logs")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        logs.push("Activating runtime".into());
        ctx.progress(&json!({"logs":logs,"step":"Activating runtime","progress":99,"total_bytes":plan.size(),"done_bytes":plan.size()})).await?;
        let host = self.clone();
        let executor = tokio::runtime::Handle::current();
        let gate = cancel.clone();
        self.catalog
            .local
            .install_runtime(
                installed,
                field(binding, "instance").to_owned(),
                cancel,
                move |info| {
                    checked(&executor.block_on(ctx.current())?)?;
                    ensure!(
                        !gate.is_cancelled() && !ctx.cancellation_requested(),
                        "installation cancelled"
                    );
                    host.catalog.save_install(&setting, info)
                },
            )
            .await?;
        logs.push("Installed".into());
        Ok(
            json!({"progress":{"logs":logs,"step":"Installed","progress":100,"total_bytes":plan.size(),"done_bytes":plan.size(),
            "tag":installer::tag(),"backend":plan.backend()}}),
        )
    }

    async fn request_install(self: &Arc<Self>, msg: &Value) -> Result<Value> {
        let rid = field(msg, "request_id");
        ensure!(
            !rid.is_empty() && rid.len() <= 200 && !rid.chars().any(char::is_control),
            "missing installation request"
        );
        let allowed = |keys: &[&str]| {
            msg.as_object().is_some_and(|m| {
                m.keys().all(|k| {
                    matches!(k.as_str(), "type" | "request_id") || keys.contains(&k.as_str())
                })
            })
        };
        if msg["type"] == "inference:install:cancel" {
            ensure!(
                allowed(&["id", "job_id"]),
                "invalid installation cancellation"
            );
            let id = msg
                .get("id")
                .or_else(|| msg.get("job_id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && s.trim() == *s)
                .context("missing job id")?
                .to_owned();
            ensure!(
                msg.get("job_id").is_none_or(|job| job == &id),
                "ambiguous job"
            );
            let work = self.work.clone();
            let cancelled = spawn_blocking(move || work.cancel_install(&id)).await??;
            return Ok(json!({"type":"inference:install:cancelled","cancelled":cancelled}));
        }
        ensure!(
            allowed(&["runtime_id", "target_id", "backend", "operation"])
                && msg["runtime_id"] == "llamacpp"
                && msg
                    .get("target_id")
                    .is_none_or(|v| v == WorkService::INSTALL_TARGET),
            "unsupported installation target"
        );
        let operation = msg.get("operation").unwrap_or(&Value::Null);
        ensure!(
            operation.is_null()
                || matches!(operation.as_str(), Some("install" | "repair" | "update")),
            "unsupported installation operation"
        );
        let backend = msg
            .get("backend")
            .map_or(Some("auto"), Value::as_str)
            .context("invalid backend")?;
        let plan = Plan::resolve(backend)?;
        let host = self.clone();
        let request = rid.to_owned();
        let mut manifest = json!({"schema":SCHEMA,"source":"user","runtime_id":"llamacpp","target_id":WorkService::INSTALL_TARGET,
            "target_label":"VARIANT-1-managed llama.cpp","operation":operation.as_str().unwrap_or("install"),
            "backend":plan.backend(),"requested_backend":backend,"tag":installer::tag(),"release_hash":plan.identity()});
        let record = spawn_blocking(move || {
            let settings = host.catalog.install_binding()?;
            manifest["binding"] = json!({"settings":settings,"instance":host.install_instance()?});
            host.work.enqueue_install(&request, &manifest)
        })
        .await??;
        let mut response = install_job(&record);
        response["type"] = "inference:install:job".into();
        Ok(response)
    }
}

impl Native {
    pub(super) fn runtime_status(&self) -> Value {
        let mut engine = self.catalog.local.status();
        engine["configured_binary"] = json!(self.catalog.local.configured_binary());
        engine
    }

    pub(super) async fn install_request(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let mut response = self
            .request_install(msg)
            .await
            .unwrap_or_else(|_| json!({"type":"error","error":"inference_operation_unavailable"}));
        if msg["request_id"].is_string() {
            response["request_id"] = field(msg, "request_id")
                .chars()
                .take(200)
                .collect::<String>()
                .into();
        }
        send(&peer.out, response.clone()).await?;
        if response["type"] == "error" {
            return Ok(());
        }
        if running(&response) {
            self.watch_install(peer, &response);
        }
        let mut page = self.platform().await?;
        page["request_id"] = response["request_id"].clone();
        send(&peer.out, page).await
    }

    async fn platform(self: &Arc<Self>) -> Result<Value> {
        let mut page = self
            .inference
            .inspect(
                &json!({"type":"inference:platform:get"}),
                self.runtime_status(),
                self,
            )
            .await?;
        self.project_launches(&mut page).await?;
        Ok(page)
    }

    pub(super) fn watch_install(self: &Arc<Self>, peer: &Peer, record: &Value) {
        let id = field(record, "id").to_owned();
        if id.is_empty() || !running(record) || record["target_id"] != WorkService::INSTALL_TARGET {
            return;
        }
        let watching = peer.installs.clone();
        {
            let Ok(mut active) = watching.lock() else {
                return;
            };
            if active.len() >= 4 || !active.insert(id.clone()) {
                return;
            }
        }
        let host = Arc::downgrade(self);
        let out = peer.out.downgrade();
        let mut previous = record.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(STEP).await;
                let (Some(host), Some(out)) = (host.upgrade(), out.upgrade()) else {
                    break;
                };
                if out.is_closed() {
                    break;
                }
                let work = host.work.clone();
                let key = id.clone();
                let Ok(Ok(job)) = spawn_blocking(move || work.installation(&key)).await else {
                    break;
                };
                let mut row = install_job(&job);
                row["type"] = "inference:install:job".into();
                if previous != row && send(&out, row.clone()).await.is_err() {
                    break;
                }
                if !running(&row) {
                    if let Ok(page) = host.platform().await {
                        let _ = send(&out, page).await;
                    }
                    break;
                }
                previous = row;
            }
            if let Ok(mut active) = watching.lock() {
                active.remove(&id);
            }
        });
    }
}

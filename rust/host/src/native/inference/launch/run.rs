use super::{digest, field, management, now, Active, Native, WorkService, SCHEMA};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::task::spawn_blocking;
use variant1_host::workspace::{JobContext, JobOutcome};
use variant1_runtime::bridge::Cancellation;

struct Stop(Cancellation);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

fn supported(job: &Value) -> bool {
    let manifest = &job["input_manifest"];
    job["kind"] == WorkService::RECIPE_LAUNCH
        && job["owner"]["kind"] == "inference_recipe"
        && job["scope"]["chat_id"] == ""
        && manifest["schema"] == SCHEMA
        && manifest["source"] == "user"
        && match manifest["restart"].as_bool() {
            Some(false) => manifest["expected_instance"].is_null(),
            Some(true) => manifest["expected_instance"]
                .as_str()
                .is_some_and(|id| id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit())),
            None => false,
        }
        && !field(&job["owner"], "id").is_empty()
        && job["owner"]["id"] == manifest["recipe"]["id"]
        && job["max_attempts"] == 1
}

impl Native {
    pub(in crate::native) fn register_recipe_launches(self: &Arc<Self>) -> Result<()> {
        let host = Arc::downgrade(self);
        self.work.register_job_handler_if(
            WorkService::RECIPE_LAUNCH,
            1,
            Some(Arc::new(supported)),
            move |ctx| {
                let host = host.upgrade();
                async move {
                    let Some(host) = host else {
                        return JobOutcome::Cancelled;
                    };
                    host.run_recipe(ctx).await
                }
            },
        )
    }

    fn checked_recipe(&self, job: &Value) -> Result<Value> {
        ensure!(
            supported(job) && job["attempt"] == 1 && job["cancel_requested"] == false,
            "invalid recipe job"
        );
        let id = field(&job["owner"], "id");
        let row = management::registered_recipe(&self.inference.profile.canonicalize()?, id)?;
        ensure!(
            job["input_manifest"]["digest"] == digest(&row)?,
            "recipe changed"
        );
        ensure!(
            self.catalog.local.status()["managed"] == true,
            "local model is not owned"
        );
        ensure!(
            self.catalog
                .local
                .file_identity(field(&row, "model_path"))?
                == job["input_manifest"]["file_identity"],
            "local model files changed"
        );
        Ok(row)
    }

    async fn run_recipe(self: &Arc<Self>, ctx: JobContext) -> JobOutcome {
        let ctx = Arc::new(ctx);
        let cancel = Stop(Cancellation::default());
        let id = field(&ctx.job()["owner"], "id");
        let mut attempted = false;
        let result = {
            let start = self.switch_recipe(ctx.clone(), cancel.0.clone(), &mut attempted);
            tokio::pin!(start);
            tokio::select! {
                biased;
                _=ctx.cancelled()=>{
                    cancel.0.cancel();
                    start.await
                }
                result=&mut start=>result,
            }
        };
        match result {
            Ok(receipt) => JobOutcome::Confirmed(receipt),
            Err(_) if ctx.cancellation_requested() => {
                if let Ok(mut state) = self.inference.launches.lock() {
                    state.record(id, "Launch cancelled");
                }
                JobOutcome::Cancelled
            }
            Err(_) => {
                let error = "Unable to launch the saved local recipe.";
                if let Ok(mut state) = self.inference.launches.lock() {
                    if attempted {
                        state.failures.add(id, std::time::Instant::now());
                    }
                    state.last_error = error.into();
                    state.record(id, error);
                }
                JobOutcome::Failed(error.into())
            }
        }
    }

    async fn switch_recipe(
        self: &Arc<Self>,
        ctx: Arc<JobContext>,
        cancel: Cancellation,
        attempted: &mut bool,
    ) -> Result<Value> {
        let job = ctx.current().await?;
        let host = self.clone();
        let row = spawn_blocking(move || {
            let _guard = host.inference.writer.guard()?;
            host.checked_recipe(&job)
        })
        .await??;
        let id = field(&row, "id").to_owned();
        let hash = digest(&row)?;
        ctx.progress(&json!({"phase":"launching","recipe_id":id}))
            .await?;
        {
            let mut state = self.inference.launches.lock()?;
            ensure!(!state.failures.blocked(&id), "recipe temporarily blocked");
            state.last_error.clear();
            state.record(&id, "Launching local model");
        }
        let writer = self.catalog.local_writer().await?;
        let host = self.clone();
        let gate = cancel.clone();
        let executor = tokio::runtime::Handle::current();
        let files = field(&ctx.job()["input_manifest"], "file_identity").to_owned();
        *attempted = true;
        let instance = self
            .catalog
            .local
            .select_cancellable(
                field(&row, "model_path"),
                field(&row, "mmproj_path"),
                ctx.job()["input_manifest"]["expected_instance"]
                    .as_str()
                    .map(str::to_owned),
                Some(&files),
                cancel,
                move |path, projector| {
                    let _guard = host.inference.writer.guard()?;
                    let job = executor.block_on(ctx.current())?;
                    host.checked_recipe(&job)?;
                    ensure!(
                        !gate.is_cancelled() && !ctx.cancellation_requested(),
                        "recipe launch cancelled"
                    );
                    writer(path, projector)
                },
            )
            .await?;
        let started = now()?;
        let mut state = self.inference.launches.lock()?;
        state.active = Some(Active {
            instance,
            row: json!({"id":id,"name":row["name"],"runtime_id":row["runtime_id"],"model_path":row["model_path"]}),
            digest: hash,
        });
        state.record(&id, "Local model ready");
        Ok(
            json!({"progress":{"phase":"ready","recipe_id":id,"runtime_id":"llamacpp","started_at":started}}),
        )
    }
}

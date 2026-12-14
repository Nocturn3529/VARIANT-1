mod catalog;
mod client;
mod history;
mod removal;
mod review;
mod storage;
#[cfg(test)]
mod tests;
mod transfer;

use super::{library, LocalEngine, Selection};
use anyhow::{ensure, Context, Result};
use client::Hub;
use history::{now, History};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use storage::Store;
use variant1_runtime::bridge::Cancellation;

pub(super) struct Downloads {
    store: Store,
    state: OnceLock<Mutex<History>>,
    admission: tokio::sync::Mutex<()>,
    shutdown: Cancellation,
}

impl Downloads {
    pub fn new(root: PathBuf) -> Self {
        let downloads = Self {
            store: Store(root),
            state: OnceLock::new(),
            admission: Default::default(),
            shutdown: Default::default(),
        };
        if downloads.store.pending_withdrawal() {
            downloads
                .state
                .get_or_init(|| Mutex::new(History::load(&downloads.store)));
        }
        downloads
    }

    fn history(&self) -> Result<MutexGuard<'_, History>> {
        self.state
            .get_or_init(|| Mutex::new(History::load(&self.store)))
            .lock()
            .map_err(|_| anyhow::anyhow!("model history unavailable"))
    }

    async fn begin(self: &Arc<Self>, api: Hub, message: &Value) -> Result<Value> {
        let _permit = self.admission.lock().await;
        ensure!(!self.shutdown.is_cancelled(), "shutting down");
        let id = message["request_id"]
            .as_str()
            .context("missing request id")?;
        ensure!(
            !id.trim().is_empty() && id.len() <= 256 && !id.chars().any(char::is_control),
            "invalid request"
        );
        let repo = message["repo"].as_str().context("missing repository")?;
        let revision = requested(message)?;
        let paths = catalog::selection(&message["paths"])?;
        let prior = {
            let store = self.clone();
            let (id, repo, revision, paths) = (
                id.to_owned(),
                repo.to_owned(),
                revision.to_owned(),
                paths.clone(),
            );
            tokio::task::spawn_blocking(move || {
                store.history()?.prior(&id, &repo, &revision, &paths)
            })
            .await??
        };
        if let Some(prior) = prior {
            ensure!(api.review.is_none(), "previous download request");
            return Ok(prior);
        }
        let catalog = tokio::select! {
            _ = self.shutdown.cancelled()=>anyhow::bail!("shutting down"),
            result=api.files(repo,revision)=>result?,
        };
        let plan = catalog.plan(&paths)?;
        if let Some(review) = &api.review {
            ensure!(
                plan.manifest() == review.manifest,
                "download metadata changed"
            );
            review.check().await?;
        }
        let target = library::download_id(repo, &catalog.revision, &paths);
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(|_| anyhow::anyhow!("job id unavailable"))?;
        let job_id = format!("download_{:032x}", u128::from_le_bytes(random));
        let job = json!({"id":job_id,"request_id":id,"repo":repo,"paths":paths,
            "revision":catalog.revision,"requested_revision":revision,"target":target,
            "status":"running","phase":"downloading","done_bytes":0,
            "projector":plan.projector,"total_bytes":plan.bytes,"started_at":now(),"error":""});
        let owner = self.clone();
        tokio::task::spawn_blocking(move || {
            let stage = owner.store.begin(&target, plan.bytes)?;
            let mut copy = job.clone();
            copy["native_stage"] = storage::incomplete::prepare(stage.path(), &plan.parts)?;
            let mut state = owner.history()?;
            ensure!(!owner.shutdown.is_cancelled(), "shutting down");
            let running = state.reserve(&owner.store, &copy)?;
            let done = running.done.clone();
            let cancel = running.cancel.clone();
            state.active.insert(job_id.clone(), running);
            drop(state);
            let stage = stage.keep();
            tokio::spawn(async move {
                let result =
                    transfer::transfer(api, &copy, plan.parts, &stage, done, &cancel).await;
                let _ = tokio::task::spawn_blocking(move || {
                    if let Ok(mut state) = owner.history() {
                        state.settle(&owner.store, &job_id, result);
                    }
                })
                .await;
            });
            Ok::<_, anyhow::Error>(job)
        })
        .await?
    }

    async fn cancel(&self, id: &str) -> Result<bool> {
        let mut settled = {
            let Some(mutex) = self.state.get() else {
                return Ok(false);
            };
            let history = mutex
                .lock()
                .map_err(|_| anyhow::anyhow!("model history unavailable"))?;
            let Some(state) = history.active.get(id) else {
                return Ok(false);
            };
            state.cancel.cancel();
            state.settled.subscribe()
        };
        settled
            .wait_for(|sent| *sent)
            .await
            .map_err(|_| anyhow::anyhow!("lost completion"))?;
        Ok(self
            .history()?
            .find(id)
            .is_some_and(|v| v["status"] == "cancelled"))
    }

    pub async fn shutdown(&self) -> Result<()> {
        self.shutdown.cancel();
        if self.state.get().is_none() {
            return Ok(());
        }
        let mut waiters = Vec::new();
        for item in self.history()?.active.values() {
            item.cancel.cancel();
            waiters.push(item.settled.subscribe());
        }
        for mut waiter in waiters {
            waiter
                .wait_for(|sent| *sent)
                .await
                .map_err(|_| anyhow::anyhow!("lost completion"))?;
        }
        Ok(())
    }
}

fn requested(message: &Value) -> Result<&str> {
    match message.get("revision") {
        None => Ok("main"),
        Some(value) => value.as_str().context("invalid revision"),
    }
}

impl LocalEngine {
    pub fn library_snapshot(&self) -> Result<Value> {
        let mut snapshot = self.0.downloads.history()?.snapshot();
        let mut system = sysinfo::System::new();
        system.refresh_memory();
        snapshot["hardware"] = json!({"ram_total_mb":system.total_memory() >> 20,
            "ram_available_mb":system.available_memory() >> 20});
        snapshot["installed"] = self.inventory(true)?.into();
        snapshot["runtime"] = self.status();
        snapshot["guarded_controls"] = true.into();
        snapshot["supported_actions"] =
            json!(["search", "files", "download", "cancel", "activate", "eject", "delete"]);
        Ok(snapshot)
    }

    pub async fn hub_request(
        &self,
        op: &str,
        message: &Value,
        credential: Option<String>,
    ) -> Result<Value> {
        self.send_hub_request(op, message, Hub::new(credential)?)
            .await
    }

    async fn send_hub_request(&self, op: &str, message: &Value, api: Hub) -> Result<Value> {
        match op {
            "search" => {
                api.search(
                    message["query"].as_str().unwrap_or_default(),
                    message["limit"].as_u64().unwrap_or(20).clamp(1, 50) as usize,
                )
                .await
            }
            "files" => Ok(serde_json::to_value(
                api.files(
                    message["repo"].as_str().context("missing repository")?,
                    requested(message)?,
                )
                .await?,
            )?),
            "download" => self.0.downloads.begin(api, message).await,
            _ => anyhow::bail!("invalid operation"),
        }
    }

    pub async fn cancel_download(&self, id: &str) -> Result<Value> {
        Ok(json!({"cancelled":self.0.downloads.cancel(id).await?}))
    }

    pub async fn delete_download(
        &self,
        model_id: String,
        clear: impl FnOnce() -> Result<()> + Send + 'static,
    ) -> Result<Value> {
        self.invalidate_prewarm();
        let permit = self.0.slot.clone().try_acquire_owned()?;
        let owner = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _lifecycle = owner.0.lifecycle.blocking_lock();
            let downloads = &owner.0.downloads;
            let mut history = downloads.history()?;
            ensure!(
                !history.read_only && !downloads.shutdown.is_cancelled(),
                "download library unavailable"
            );
            let item = owner
                .installed()?
                .into_iter()
                .find(|item| item["id"] == model_id && item["managed_download"] == true)
                .context("unknown download")?;
            let root = owner.0.library.root.join("huggingface");
            let model = Path::new(item["path"].as_str().context("missing model")?);
            let relative = model.strip_prefix(&root)?;
            let id = relative
                .iter()
                .next()
                .and_then(|s| s.to_str())
                .context("invalid model id")?;
            let directory = root.join(id);
            let state = owner.state();
            let selected = [&state.selected.path, &state.selected.projector]
                .iter()
                .any(|path| Path::new(path).starts_with(&directory));
            ensure!(
                state.switching.is_none() && !(selected && state.live.is_some()),
                "model in use"
            );
            drop(state);
            downloads.store.remove(id, &item["source"], || {
                if selected {
                    clear()?;
                    owner.state().selected = Selection::default();
                }
                Ok(())
            })?;
            if history.save(&downloads.store).is_err() {
                history.warning = "Model removed. Download history could not be saved.";
            }
            Ok(json!({"deleted":model_id}))
        })
        .await?
    }
}

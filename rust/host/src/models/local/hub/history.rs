use super::super::library::download_id;
use super::storage::Store;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use tokio::sync::watch;
use variant1_runtime::bridge::Cancellation;

const TERMINAL: [&str; 4] = ["done", "failed", "interrupted", "cancelled"];
fn terminal(job: &Value) -> bool {
    TERMINAL.contains(&job["status"].as_str().unwrap_or_default())
}

pub(super) fn manifest(job: &Value) -> Value {
    json!({"repo":job["repo"],"revision":job["revision"],"paths":job["paths"],
        "projector":job["projector"].as_str().unwrap_or_default()})
}

fn committed(store: &Store, job: &Value) -> bool {
    let valid = || -> Option<bool> {
        let id = job["target"].as_str()?;
        let files: Vec<String> = serde_json::from_value(job["paths"].clone()).ok()?;
        if files.is_empty() || files.len() > 256 {
            return None;
        }
        let expected = download_id(job["repo"].as_str()?, job["revision"].as_str()?, &files);
        Some(id == expected && store.committed(id, &manifest(job)))
    };
    valid().unwrap_or(false)
}

pub(super) fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

pub(super) struct Running {
    pub cancel: Cancellation,
    pub done: Arc<AtomicU64>,
    pub settled: watch::Sender<bool>,
}

#[derive(Default)]
pub(super) struct History {
    pub jobs: Vec<Value>,
    pub active: BTreeMap<String, Running>,
    revision: u64,
    pub warning: &'static str,
    pub read_only: bool,
}

impl History {
    pub fn load(store: &Store) -> Self {
        let mut history = Self::default();
        if store.recover_withdrawal().is_err() {
            return Self {
                read_only: true,
                warning: "A pending model removal needs review. The remaining files were retained.",
                ..Self::default()
            };
        }
        if history.recover(store).is_err() {
            return Self {
                read_only: true,
                warning: "Download history could not be read. Installed files are still available.",
                ..Self::default()
            };
        }
        history
    }

    fn recover(&mut self, store: &Store) -> Result<()> {
        let Some(data) = store.load()? else {
            return Ok(());
        };
        self.revision = data["revision"].as_u64().unwrap_or_default();
        let mut ids = BTreeSet::new();
        let rows = data["jobs"].as_array().context("invalid history")?;
        ensure!(rows.len() <= 1000, "oversized history");
        let mut changed = false;
        for row in rows {
            let mut job = row.clone();
            let id = row["id"].as_str().context("missing job id")?;
            ensure!(
                ids.insert(id) && row["status"].is_string(),
                "invalid history"
            );
            if !terminal(&job) || job["status"] == "failed" {
                if committed(store, &job) {
                    job["status"] = "done".into();
                    job["phase"] = "done".into();
                    job["error"] = "".into();
                    job["done_bytes"] = row["total_bytes"].clone();
                    changed = true;
                } else if job["status"] != "failed" {
                    job["status"] = "interrupted".into();
                    job["phase"] = "interrupted".into();
                    job["error"] = "Download interrupted by application restart.".into();
                    changed = true;
                }
            }
            if job.get("native_stage").is_some() {
                if store.discard_stage(&job).is_ok() {
                    job.as_object_mut().unwrap().remove("native_stage");
                    changed = true;
                } else {
                    self.warning = "An interrupted transfer needs review. Its files were retained.";
                }
            }
            self.jobs.push(job);
        }
        if changed && self.save(store).is_err() {
            self.warning = "Recovered download state could not be saved.";
        }
        Ok(())
    }

    pub fn find(&self, id: &str) -> Option<&Value> {
        self.jobs.iter().find(|job| job["id"] == id)
    }

    fn projected(&self, job: &Value) -> Value {
        let mut item = json!({});
        for key in [
            "id",
            "request_id",
            "repo",
            "revision",
            "requested_revision",
            "paths",
            "target",
            "status",
            "phase",
            "started_at",
            "finished_at",
            "projector",
            "done_bytes",
            "total_bytes",
        ] {
            if let Some(value) = job.get(key) {
                item[key] = value.clone();
            }
        }
        item["error"] = match job["status"].as_str() {
            Some("interrupted") => "Download interrupted by application restart.",
            Some("cancelled") => "Download cancelled.",
            Some("failed") => "The transfer failed or its files could not be verified.",
            _ => "",
        }
        .into();
        if let Some(state) = job["id"].as_str().and_then(|id| self.active.get(id)) {
            item["done_bytes"] = state.done.load(Ordering::Relaxed).into();
        }
        item
    }

    pub fn snapshot(&self) -> Value {
        let jobs: Vec<_> = self.jobs.iter().map(|job| self.projected(job)).collect();
        json!({"revision":self.revision,"warning":self.warning,"jobs":jobs})
    }

    pub fn prior(
        &self,
        request: &str,
        repo: &str,
        revision: &str,
        paths: &[String],
    ) -> Result<Option<Value>> {
        if let Some(job) = self.jobs.iter().find(|job| job["request_id"] == request) {
            ensure!(
                job["repo"] == repo
                    && job["requested_revision"] == revision
                    && job["paths"] == json!(paths),
                "download request already in use"
            );
            return Ok(Some(self.projected(job)));
        }
        ensure!(
            !self.read_only && self.active.len() < 2,
            "download admission unavailable"
        );
        Ok(None)
    }

    pub fn reserve(&mut self, store: &Store, job: &Value) -> Result<Running> {
        ensure!(
            !self
                .jobs
                .iter()
                .any(|other| other["target"] == job["target"] && !terminal(other)),
            "duplicate transfer"
        );
        let old = self.jobs.clone();
        self.jobs.push(job.clone());
        if let Err(e) = self.save(store) {
            self.jobs = old;
            return Err(e);
        }
        let state = Running {
            cancel: Cancellation::default(),
            done: Arc::default(),
            settled: watch::channel(false).0,
        };
        Ok(state)
    }

    pub fn save(&mut self, store: &Store) -> Result<()> {
        ensure!(!self.read_only, "invalid download history");
        while self.jobs.len() > 100 {
            let i = self
                .jobs
                .iter()
                .position(|job| terminal(job) && job.get("native_stage").is_none())
                .context("download limit")?;
            self.jobs.remove(i);
        }
        let revision = self.revision.checked_add(1).context("invalid revision")?;
        store.save(&json!({"revision":revision,"jobs":self.jobs}))?;
        self.revision = revision;
        Ok(())
    }

    pub fn settle(
        &mut self,
        store: &Store,
        id: &str,
        result: Result<BTreeMap<String, super::library::Stamp>>,
    ) {
        let Some(state) = self.active.remove(id) else {
            return;
        };
        let job = self.jobs.iter_mut().find(|job| job["id"] == id).unwrap();
        let (status, error) = if state.cancel.is_cancelled() {
            drop(result);
            ("cancelled", "Download cancelled.")
        } else if result
            .and_then(|files| store.finish_stage(job, files))
            .is_ok()
        {
            ("done", "")
        } else {
            (
                "failed",
                "The transfer failed or its files could not be verified.",
            )
        };
        if status == "done" || store.discard_stage(job).is_ok() {
            job.as_object_mut().unwrap().remove("native_stage");
        } else {
            self.warning = "An interrupted transfer needs review. Its files were retained.";
        }
        job["done_bytes"] = state.done.load(Ordering::Relaxed).into();
        job["finished_at"] = now().into();
        job["status"] = status.into();
        job["phase"] = status.into();
        job["error"] = error.into();
        if self.save(store).is_err() {
            self.warning = "Download status could not be saved. Refresh the installed model list.";
        }
        state.settled.send_replace(true);
    }
}

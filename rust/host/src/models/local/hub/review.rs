use super::{catalog, ensure, json, Context, Hub, LocalEngine, Result, Value};
use std::sync::Arc;

pub(super) struct Review {
    pub manifest: Value,
    pub admit: Arc<dyn Fn() -> Result<()> + Send + Sync>,
    pub lookup: Option<Arc<dyn Fn() -> Result<String> + Send + Sync>>,
}

impl Review {
    pub(super) async fn check(&self) -> Result<()> {
        let admit = self.admit.clone();
        tokio::task::spawn_blocking(move || admit()).await?
    }
}

impl catalog::Plan {
    pub(super) fn manifest(&self) -> Value {
        let mut files = self.parts.iter().collect::<Vec<_>>();
        files.sort_unstable_by_key(|part| &part.path);
        json!({"files":files,"total_bytes":self.bytes})
    }
}

impl LocalEngine {
    pub fn hub_generation(&self) -> u64 {
        self.state().sequence
    }

    pub fn active_download_count(&self) -> Option<usize> {
        let downloads = &self.0.downloads;
        let _permit = downloads.admission.try_lock().ok()?;
        match downloads.state.get() {
            None => Some(0),
            Some(state) => Some(state.try_lock().ok()?.active.len()),
        }
    }

    pub fn hub_job_active(&self, job_id: &str) -> Result<bool> {
        let downloads = &self.0.downloads;
        if downloads.state.get().is_none() {
            return Ok(false);
        }
        let history = downloads.history()?;
        Ok(history.active.contains_key(job_id)
            && history
                .find(job_id)
                .is_some_and(|job| job["status"] == "running"))
    }

    pub fn hub_repository(repo: &str) -> Result<()> {
        catalog::repo_id(repo).map(|_| ())
    }

    pub fn hub_manifest(catalog: &Value, action: &Value) -> Result<Value> {
        let listing: catalog::Catalog = serde_json::from_value(catalog.clone())?;
        ensure!(
            action["repo"] == listing.repo && action["revision"] == listing.revision,
            "changed download source"
        );
        let paths = catalog::selection(&action["paths"])?;
        ensure!(action["paths"] == json!(paths), "ambiguous file selection");
        Ok(listing.plan(&paths)?.manifest())
    }

    pub async fn reviewed_hub_request(
        &self,
        request_id: &str,
        action: &Value,
        manifest: Value,
        admit: impl Fn() -> Result<()> + Send + Sync + 'static,
        lookup: Option<impl Fn() -> Result<String> + Send + Sync + 'static>,
    ) -> Result<Value> {
        let op = action["operation"].as_str().context("missing operation")?;
        ensure!(
            action["credential"]
                == if lookup.is_some() {
                    "saved"
                } else {
                    "anonymous"
                }
                && manifest.is_null() == (op != "download"),
            "inconsistent review"
        );
        let mut api = Hub::new(None)?;
        api.review = Some(Review {
            manifest,
            admit: Arc::new(admit),
            lookup: lookup.map(|lookup| Arc::new(lookup) as _),
        });
        let mut message = action.clone();
        message["request_id"] = request_id.into();
        self.send_hub_request(op, &message, api).await
    }
}

#[cfg(test)]
mod tests;

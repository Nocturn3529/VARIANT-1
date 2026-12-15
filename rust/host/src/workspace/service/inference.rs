use super::{jobs, records, store, WorkService};
use anyhow::{ensure, Context, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::time::Instant;

fn pending(db: &Connection) -> Result<Option<Value>> {
    let mut statement = db.prepare_cached(
        "SELECT * FROM work_job WHERE kind IN (?,?) AND status IN ('queued','leased','running','waiting')
         ORDER BY created_at,job_id LIMIT 2",
    )?;
    let mut rows = statement.query([WorkService::RECIPE_LAUNCH, WorkService::PYTHON_LAUNCH])?;
    let current = rows.next()?.map(records::job).transpose()?;
    ensure!(rows.next()?.is_none(), "ambiguous pending recipe launches");
    if let Some(job) = &current {
        ensure!(
            job["scope"] == records::normalized_scope(&json!({}))?
                && job["owner"]["kind"] == "inference_recipe"
                && job["owner"]["id"].as_str().is_some_and(|id| !id.is_empty())
                && job["owner"]["id"] == job["input_manifest"]["recipe"]["id"],
            "invalid recipe launch ownership"
        );
    }
    Ok(current)
}

impl WorkService {
    pub(in crate::workspace) const PYTHON_LAUNCH: &'static str =
        "inference.runtime.recipe.launch.v1";
    pub const RECIPE_LAUNCH: &'static str = "inference.runtime.recipe.launch.native.v1";

    pub fn pending_recipe(&self) -> Result<Option<Value>> {
        self.access(|db| pending(db))
    }

    pub fn enqueue_recipe(
        &self,
        request_id: &str,
        manifest: &Value,
        allow_new: bool,
    ) -> Result<Value> {
        let request = store::clean(request_id, 200, true)?;
        let owner = store::clean(
            manifest["recipe"]["id"].as_str().unwrap_or_default(),
            120,
            true,
        )?;
        self.reserve(|db| {
            if let Some(current) = pending(db)? {
                ensure!(
                    current["kind"] == Self::RECIPE_LAUNCH && current["owner"]["id"] == owner && current["idempotency_key"] == request,
                    "another recipe launch is in progress"
                );
            }
            let mut manifest = manifest.clone();
            {
                let mut query = db.prepare_cached("SELECT * FROM work_job WHERE owner_kind='inference_recipe' AND owner_id=? AND kind IN (?,?) AND idempotency_key=? LIMIT 2")?;
                let mut rows = query.query([owner, Self::RECIPE_LAUNCH, Self::PYTHON_LAUNCH, request])?;
                if let Some(previous) = rows.next()?.map(records::job).transpose()? {
                    ensure!(previous["kind"] == Self::RECIPE_LAUNCH && rows.next()?.is_none(), "conflicting recipe launch");
                    if manifest["restart"] == true {
                        manifest["expected_instance"] = previous["input_manifest"]["expected_instance"].clone();
                    }
                }else{
                    ensure!(allow_new,"recipe launch temporarily blocked");
                }
            }
            jobs::enqueue(
                db,
                &json!({
                    "kind":Self::RECIPE_LAUNCH,"owner_kind":"inference_recipe","owner_id":owner,
                    "scope":{},"input_manifest":manifest,"idempotency_key":request,"max_attempts":1
                }),
            )
        })
    }

    pub fn queued_python_fingerprint(job: &Value) -> Option<String> {
        let recipe = &job["input_manifest"]["recipe"];
        let lease = &job["lease"];
        if job["kind"] != Self::PYTHON_LAUNCH
            || job["status"] != "queued"
            || job["revision"] != 1
            || job["attempt"] != 0
            || job["cancel_requested"] != false
            || !job["cancel_reason"].is_null()
            || lease["epoch"] != 0
            || !lease["owner"].is_null()
            || lease["continuation"] != false
            || lease["expires_at"].as_f64() != Some(0.0)
            || ["started_at", "completed_at", "heartbeat_at"]
                .iter()
                .any(|k| job[*k].as_f64() != Some(0.0))
            || !job["progress"].as_object()?.is_empty()
            || !job["artifact_refs"].as_array()?.is_empty()
            || ["error", "result_ref", "diagnostics_ref"]
                .iter()
                .any(|k| !job[*k].is_null())
            || !matches!(
                job["input_manifest"]["source"].as_str(),
                Some("user" | "autostart")
            )
            || (recipe["runtime_id"].as_str()? == "llamacpp"
                && ["node_id", "remote_recipe_id"]
                    .iter()
                    .all(|k| recipe[*k].as_str().unwrap_or_default().is_empty()))
        {
            return None;
        }
        store::fingerprint("inference.recipe.queued", job).ok()
    }

    pub fn cancel_queued_python_recipe(
        &self,
        fingerprint: &str,
        current_recipe: &Value,
        expires: Instant,
    ) -> Result<()> {
        self.write(|db| {
            let job = pending(db)?.context("no queued launch")?;
            ensure!(
                Self::queued_python_fingerprint(&job).as_deref() == Some(fingerprint)
                    && job["input_manifest"]["recipe"] == *current_recipe
                    && Instant::now() < expires,
                "queued launch changed"
            );
            let cancelled = jobs::cancel(
                db,
                "",
                job["job_id"].as_str().context("missing job")?,
                "cancelled by user",
                &job["revision"],
            )?
            .context("missing queued launch")?;
            ensure!(cancelled["status"] == "cancelled", "launch not cancelled");
            Ok(())
        })
    }

    pub fn cancel_recipe(&self, expected_job_id: &str) -> Result<bool> {
        self.write(|db| {
            let Some(job) = pending(db)? else {
                return Ok(false);
            };
            let current = job["job_id"].as_str().unwrap_or_default();
            ensure!(
                !current.is_empty() && current == expected_job_id,
                "recipe launch changed"
            );
            Ok(jobs::cancel(db, "", current, "cancelled by user", &job["revision"])?.is_some())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_python_cancellation_checks_expiry_in_the_transaction() -> Result<()> {
        assert!(std::env::var_os("VARIANT1_WORK_DB").is_none());
        let profile = tempfile::tempdir()?;
        let work = WorkService::open(profile.path(), "review", 1)?;
        let recipe = json!({"id":"earlier","runtime_id":"vllm","name":"Dormant"});
        let job = work.enqueue(&json!({
            "kind": WorkService::PYTHON_LAUNCH, "owner_kind":"inference_recipe",
            "owner_id":"earlier","scope":{},"max_attempts":1,
            "input_manifest":{"recipe":recipe,"source":"user"},
        }))?;
        let key = WorkService::queued_python_fingerprint(&job).context("missing review")?;
        let expired = work.cancel_queued_python_recipe(&key, &recipe, Instant::now());
        assert!(expired.is_err());
        assert_eq!(work.pending_recipe()?.as_ref(), Some(&job));
        work.cancel_queued_python_recipe(
            &key,
            &recipe,
            Instant::now() + std::time::Duration::from_secs(10),
        )?;
        assert!(work.pending_recipe()?.is_none());
        let after = work.get(job["job_id"].as_str().unwrap())?;
        assert_eq!(after["status"], "cancelled");
        assert_eq!(after["attempt"], 0);
        Ok(())
    }
}

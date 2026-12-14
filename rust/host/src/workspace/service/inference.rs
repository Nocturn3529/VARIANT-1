use super::{jobs, records, store, WorkService};
use anyhow::{ensure, Result};
use rusqlite::Connection;
use serde_json::{json, Value};

const PYTHON_LAUNCH: &str = "inference.runtime.recipe.launch.v1";

fn pending(db: &Connection) -> Result<Option<Value>> {
    let mut statement = db.prepare_cached(
        "SELECT * FROM work_job WHERE kind IN (?,?) AND status IN ('queued','leased','running','waiting')
         ORDER BY created_at,job_id LIMIT 2",
    )?;
    let mut rows = statement.query([WorkService::RECIPE_LAUNCH, PYTHON_LAUNCH])?;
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
        self.write(|db| {
            ensure!(!self.0.dispatch.stopping(), "work service stopping");
            if let Some(current) = pending(db)? {
                ensure!(
                    current["kind"] == Self::RECIPE_LAUNCH && current["owner"]["id"] == owner && current["idempotency_key"] == request,
                    "another recipe launch is in progress"
                );
            }
            let mut manifest = manifest.clone();
            {
                let mut query = db.prepare_cached("SELECT * FROM work_job WHERE owner_kind='inference_recipe' AND owner_id=? AND kind IN (?,?) AND idempotency_key=? LIMIT 2")?;
                let mut rows = query.query([owner, Self::RECIPE_LAUNCH, PYTHON_LAUNCH, request])?;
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

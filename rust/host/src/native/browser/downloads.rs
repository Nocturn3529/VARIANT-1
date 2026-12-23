use super::{field, journal::Operation, Request};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::task::spawn_blocking;
use variant1_runtime::artifact_tools::ArtifactTools;

const INVALID: &str =
    "Cannot verify this browser download. Inspect the original operation before continuing.";
const SCHEMA: &str = "variant1.browser-download.v1";

fn project(view: &mut Value, rows: Vec<Value>) {
    let completed = rows.iter().find(|r| r["state"] == "completed");
    let state = if rows.iter().any(|r| r["state"] == "failed") {
        "failed"
    } else if completed.is_some() {
        "completed"
    } else {
        "not_observed_yet"
    };
    view["download_state"] = state.into();
    view["download"] = completed.cloned().unwrap_or(Value::Null);
    view["downloads"] = Value::Array(rows);
}

fn bind(tools: &ArtifactTools, row: &mut Value) -> Result<()> {
    if row["state"] == "failed" {
        ensure!(
            row["artifact_ref"].is_null() && row["sha256"].is_null() && row["bytes"] == 0,
            INVALID
        );
        row["recovery"] =
            "Browser could not store the file. Inspect the operation before acting again.".into();
        return Ok(());
    }
    ensure!(row["state"] == "completed", INVALID);
    let blob = tools.blob(row["artifact_ref"].as_str().context(INVALID)?)?;
    let meta = &blob["$variant1_handle"]["metadata"];
    ensure!(
        meta["bytes"] == row["bytes"]
            && meta["sha256"] == row["sha256"]
            && meta["scope"] == row["scope"]["chat_id"],
        INVALID
    );
    row["artifact"] = blob;
    Ok(())
}

impl Request<'_> {
    pub(super) async fn read_downloads(&self, references: Value, limit: usize) -> Result<Value> {
        ensure!(
            self.approved_managed(),
            "Downloads require an approved managed browser."
        );
        self.check_journal_selection().await?;
        let session = self.session_id();
        let call = self.call.clone();
        let store = self.browser.artifacts.clone();
        let cancel = self.cancel.clone();
        let result = spawn_blocking(move || -> Result<_> {
            let tools = ArtifactTools::new(
                store.clone(),
                &call.cwd,
                &call.chat_id,
                &call.origin,
                &call.dispatch,
            )?;
            let mut history = Vec::new();
            for item in references.as_array().context(INVALID)? {
                ensure!(!cancel.is_cancelled(), INVALID);
                let manifest = item["manifest"].as_str().context(INVALID)?;
                let raw = store.read_bytes_bounded(manifest, &call.chat_id, 64 * 1024)?;
                let mut rows: Vec<Value> = serde_json::from_slice(&raw)?;
                ensure!((1..=8).contains(&rows.len()), INVALID);
                for row in &mut rows {
                    ensure!(
                        row["schema"] == SCHEMA
                            && row["operation_id"] == item["operation_id"]
                            && row["target_id"] == item["target_id"]
                            && row["session_id"] == session
                            && row["scope"]["chat_id"] == call.chat_id,
                        INVALID
                    );
                    bind(&tools, row)?;
                }
                history.extend(rows);
                if history.len() >= limit {
                    history.truncate(limit);
                    break;
                }
            }
            Ok(Value::Array(history))
        })
        .await??;
        self.check_journal_selection().await?;
        Ok(result)
    }

    pub(super) async fn replay_downloads(
        &self,
        operation: &Operation,
        view: &mut Value,
    ) -> Result<()> {
        if let Some(reference) = operation.download_manifest() {
            let source = json!([{"operation_id":operation.id(),"target_id":operation.target(),"manifest":reference}]);
            let Value::Array(rows) = self.read_downloads(source, 8).await? else {
                anyhow::bail!(INVALID)
            };
            project(view, rows);
        }
        Ok(())
    }

    pub(super) async fn commit_downloads(
        &self,
        operation: &mut Operation,
        id: &str,
        view: &mut Value,
    ) -> Result<()> {
        let files = std::mem::take(&mut *self.downloads.lock().unwrap());
        if files.is_empty() {
            ensure!(view["document_state"] != "attachment", INVALID);
            if self.approved_managed()
                && view["action"] == "read"
                && view["url"] == "about:blank"
                && view["text"] == ""
                && view["elements"].as_array().is_some_and(|e| e.is_empty())
            {
                if let Value::Array(rows) = self.attachment_for(operation).await? {
                    if let Some(first) = rows.first() {
                        view["document_state"] = "attachment".into();
                        view["observation_status"] = "unavailable".into();
                        view["download_operation_id"] = first["operation_id"].clone();
                        project(view, rows);
                    }
                }
            }
            if self.approved_managed()
                && matches!(field(view, "action"), "navigate" | "click" | "keys")
            {
                project(view, Vec::new());
            }
            return Ok(());
        }
        ensure!(self.approved_managed() && files.len() <= 8, INVALID);
        self.check_journal_selection().await?;
        let operation_id = operation.id().to_owned();
        let target = operation.target().to_owned();
        let tab = id.to_owned();
        let session = self.session_id();
        let store = self.browser.artifacts.clone();
        let call = self.call.clone();
        let cancel = self.cancel.clone();
        let (manifest, rows) = spawn_blocking(move || -> Result<_> {
            let mut rows = Vec::with_capacity(files.len());
            let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
            for file in files {
                ensure!(!cancel.is_cancelled(), INVALID);
                let mut row = file.publish(&store, &call.chat_id, &tab)?;
                let download_id = format!("download_{}", &super::secret()?[..32]);
                let mut audit = json!({
                    "schema": SCHEMA, "download_id": download_id,
                    "session_id": session, "operation_id": operation_id, "target_id": target,
                    "scope": {"chat_id": call.chat_id}, "url": "", "revision": 1,
                    "created_at": now, "updated_at": now
                });
                audit
                    .as_object_mut()
                    .context(INVALID)?
                    .append(row.as_object_mut().context(INVALID)?);
                rows.push(audit);
            }
            ensure!(!cancel.is_cancelled(), INVALID);
            let manifest = store.put_json(
                &Value::Array(rows.clone()),
                "browser_download_manifest",
                &call.chat_id,
            )?;
            let tools = ArtifactTools::new(
                store,
                &call.cwd,
                &call.chat_id,
                &call.origin,
                &call.dispatch,
            )?;
            for row in &mut rows {
                bind(&tools, row)?;
            }
            Ok((manifest, rows))
        })
        .await??;
        self.check_journal_selection().await?;
        let output = if view.get("$variant1_handle").is_some() {
            let metadata = &mut view["$variant1_handle"]["metadata"];
            metadata["operation_id"] = operation.id().into();
            metadata
        } else {
            view
        };
        let metadata = output
            .get("document_epoch")
            .unwrap_or(&output["target"]["document_epoch"]);
        let epoch = if output["url"] == "about:blank"
            && (output["document_state"] == "attachment" || output.get("action").is_none())
        {
            Some(metadata.as_u64().filter(|v| *v > 0).context(INVALID)?)
        } else {
            None
        };
        operation.accept_downloads(manifest, epoch)?;
        project(output, rows);
        Ok(())
    }
}

use super::{Request, DENIED};
use crate::native::browser::journal::Operation;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use tokio::task::spawn_blocking;
use variant1_runtime::artifact_tools::ArtifactTools;
use variant1_runtime::browser::TraceArchive;

const SCHEMA: &str = "variant1.browser-trace-grant.v1";

impl Request<'_> {
    pub(super) async fn publish_trace(
        &self,
        op: &mut Operation,
        id: &str,
        label: &str,
        archive: TraceArchive,
    ) -> Result<Value> {
        self.check_journal_selection().await?;
        let operation = op.id().to_owned();
        let session = self.session_id();
        let store = self.browser.artifacts.clone();
        let call = self.call.clone();
        let cancel = self.cancel.clone();
        let trace_id = id.to_owned();
        let name = label.to_owned();
        let (manifest, blob) = spawn_blocking(move || -> Result<_> {
            ensure!(!cancel.is_cancelled(), DENIED);
            let reference = archive.publish(&store, &call.chat_id, &call.run_id, &trace_id)?;
            let metadata = json!({
                "schema":SCHEMA,"trace_id":trace_id,"name":name,"operation_id":operation,
                "session_id":session, "chat_id":call.chat_id, "artifact_ref":reference
            });
            let manifest = store.put_json(&metadata, "browser_trace_manifest", &call.chat_id)?;
            let tools = ArtifactTools::new(
                store,
                &call.cwd,
                &call.chat_id,
                &call.origin,
                &call.dispatch,
            )?;
            Ok((manifest, tools.blob(&reference)?))
        })
        .await??;
        self.check_journal_selection().await?;
        op.accept_trace(manifest)?;
        Ok(self.trace_handle(id, label, "completed", op.id(), Some(blob)))
    }

    pub(in crate::native::browser) async fn trace_history(
        &self,
        references: Value,
    ) -> Result<Value> {
        ensure!(self.approved_managed(), DENIED);
        self.check_journal_selection().await?;
        let session = self.session_id();
        let call = self.call.clone();
        let store = self.browser.artifacts.clone();
        let cancel = self.cancel.clone();
        let rows = spawn_blocking(move || -> Result<_> {
            let tools = ArtifactTools::new(
                store.clone(),
                &call.cwd,
                &call.chat_id,
                &call.origin,
                &call.dispatch,
            )?;
            let mut results = Vec::new();
            for reference in references.as_array().context(DENIED)? {
                ensure!(!cancel.is_cancelled(), DENIED);
                let manifest = reference["manifest"].as_str().context(DENIED)?;
                let data = store.read_bytes_bounded(manifest, &call.chat_id, 4096)?;
                let meta: Value = serde_json::from_slice(&data)?;
                ensure!(
                    meta["schema"] == SCHEMA
                        && meta["session_id"] == session
                        && meta["chat_id"] == call.chat_id
                        && meta["operation_id"] == reference["operation_id"],
                    DENIED
                );
                let blob = tools.blob(meta["artifact_ref"].as_str().context(DENIED)?)?;
                results.push((meta, blob));
            }
            Ok(results)
        })
        .await??;
        self.check_journal_selection().await?;
        let mut history = Vec::with_capacity(rows.len());
        for (meta, blob) in rows {
            history.push(self.trace_handle(
                meta["trace_id"].as_str().context(DENIED)?,
                meta["name"].as_str().context(DENIED)?,
                "completed",
                meta["operation_id"].as_str().context(DENIED)?,
                Some(blob),
            ));
        }
        Ok(Value::Array(history))
    }
}

use super::{field, send, Native, Peer};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::Arc;

mod review;
pub(super) use review::HubReviews;

impl Native {
    async fn library_command(
        self: &Arc<Self>,
        peer: &mut Peer,
        op: &str,
        msg: &Value,
    ) -> Result<Value> {
        if matches!(op, "review" | "confirm") {
            return self.review_hub(peer, msg).await;
        }
        if !matches!(op, "list" | "get") {
            peer.hub_reviews = HubReviews::default();
            ensure!(
                ![
                    "action",
                    "review_id",
                    "approved",
                    "origin",
                    "credential",
                    "credential_revision",
                    "catalog_id",
                    "hub_review"
                ]
                .iter()
                .any(|key| msg.get(key).is_some()),
                "Unexpected review fields."
            );
            ensure!(
                peer.pinned.is_none(),
                "Use the main window to change the local model."
            );
            if op != "set" {
                ensure!(
                    !field(msg, "request_id").is_empty(),
                    "Model changes require a request ID."
                );
            }
        }
        let engine = self.catalog.local.clone();
        match op {
            "list" => tokio::task::spawn_blocking(move || engine.models()).await?,
            "get" => self.hub_inventory(peer, msg).await,
            "search" | "files" | "download" => {
                let host = self.clone();
                let token = tokio::task::spawn_blocking(move || {
                    super::service_settings::model_hub_token(&host.integrations.search)
                })
                .await??;
                engine.hub_request(op, msg, token).await
            }
            "cancel" => engine.cancel_download(field(msg, "job_id")).await,
            "delete" => {
                self.catalog
                    .delete_local(field(msg, "model_id").to_owned())
                    .await
            }
            "activate" | "set" => {
                let id = field(msg, "model_id").to_owned();
                let host = self.clone();
                let path = field(msg, "path").to_owned();
                let lookup = id.clone();
                let by_id = op == "activate";
                let target = tokio::task::spawn_blocking(move || {
                    if by_id {
                        host.catalog
                            .local
                            .installed()
                            .ok()?
                            .into_iter()
                            .find(|item| item["id"] == lookup)
                    } else {
                        host.catalog.local_target(&path)
                    }
                })
                .await?
                .context("This local model is unavailable.")?;
                let projector = field(msg, "mmproj");
                ensure!(
                    projector.is_empty() || !by_id && projector == field(&target, "mmproj"),
                    "This projector is unavailable."
                );
                let path = field(&target, "path");
                let projector = field(&target, "mmproj");
                if by_id
                    && [
                        "expected_file_identity",
                        "expected_current_model",
                        "expected_instance",
                    ]
                    .iter()
                    .any(|key| msg.get(key).is_some())
                {
                    engine
                        .activate(path, projector, msg, self.catalog.local_writer().await?)
                        .await?;
                } else {
                    self.catalog
                        .select_local(path, projector)
                        .await
                        .context("The local model did not start.")?;
                }
                if by_id {
                    Ok(json!({"status":"switched","id":id}))
                } else {
                    tokio::task::spawn_blocking(move || engine.models()).await?
                }
            }
            "eject" => {
                let expected = msg
                    .get("expected_instance")
                    .map(|value| value.as_str().context("invalid process identity"))
                    .transpose()?;
                self.evict_process(engine.eviction_target()?, None, expected)
                    .await?;
                Ok(json!({"status":"ejected","model":engine.current()}))
            }
            _ => bail!("This library operation is not available in the native host."),
        }
    }

    pub(super) async fn model_library(
        self: &Arc<Self>,
        peer: &mut Peer,
        msg: &Value,
    ) -> Result<()> {
        let kind = field(msg, "type");
        let modern = kind.starts_with("local-models:");
        let operation = kind.split_once(':').map(|(_, v)| v).unwrap_or_default();
        let request = field(msg, "request_id");
        let outcome = if modern && matches!(operation, "list" | "set") {
            Err(anyhow::anyhow!("Unsupported model operation."))
        } else {
            self.library_command(peer, operation, msg).await
        };
        let mut response = match (modern, outcome) {
            (false, Ok(result)) => result,
            (false, Err(_)) => {
                json!({"type":"models:error","error":"Local model operation failed."})
            }
            (true, Ok(result)) => {
                json!({"type":"local-models:result","operation":operation,"ok":true,"result":result})
            }
            (true, Err(_)) => json!({"type":"local-models:result","operation":operation,"ok":false,
                "error":{"code":"local_models_operation_failed","message":"Check the installed model and active runtime."}}),
        };
        if modern || !request.is_empty() {
            response["request_id"] = request.into();
        }
        send(&peer.out, response).await
    }
}

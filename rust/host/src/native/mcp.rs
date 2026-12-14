use super::{field, Admission, Native, Peer};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use variant1_runtime::bridge::Cancellation;
use variant1_runtime::mcp_registry::spec_digest;

mod grants;
pub(super) use grants::Grants;

struct Pending(Cancellation);
impl Drop for Pending {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl Native {
    pub(super) async fn mcp_control(
        self: &Arc<Self>,
        peer: &Peer,
        msg: &Value,
        request: &str,
    ) -> Result<Value> {
        let chat = peer.viewed.as_str();
        ensure!(
            peer.pinned.is_none()
                && !chat.is_empty()
                && msg["chat_id"] == chat
                && msg.get("session_id").is_none_or(|id| id == chat)
                && !*self.stopping.borrow()
                && self.interactive_chat(chat).await,
            "scope"
        );
        ensure!(
            !request.is_empty()
                && request.len() <= 512
                && msg["request_id"] == request
                && !request.chars().any(char::is_control),
            "request_id is required"
        );
        let action = field(msg, "action");
        let (read, fields): (bool, &[&str]) = match field(msg, "type") {
            "mcp-v2:catalog" => (true, &["server_id", "kind", "query", "limit"]),
            "mcp-v2:invoke" => (
                false,
                &[
                    "operation",
                    "lease",
                    "arguments",
                    "mcp_request_id",
                    "preview",
                    "approved_invoke_digest",
                ],
            ),
            "mcp-v2:server" => match action {
                "list" | "status" => (true, &["action", "server_id"]),
                "preview" => (true, &["action", "server_id", "spec"]),
                "connect" => (
                    false,
                    &[
                        "action",
                        "server_id",
                        "spec",
                        "approved_spec_digest",
                        "credential_values",
                    ],
                ),
                "reconnect" => (false, &["action", "server_id", "approved_spec_digest"]),
                "disconnect" | "remove" | "refresh" | "ping" => (false, &["action", "server_id"]),
                _ => bail!("unsupported operation"),
            },
            _ => bail!("unsupported operation"),
        };
        ensure!(!self.trial || read, "scope");
        ensure!(
            msg.as_object().is_some_and(|o| o.keys().all(|key| matches!(
                key.as_str(),
                "type" | "request_id" | "chat_id" | "session_id"
            ) || fields
                .contains(&key.as_str()))),
            "scope"
        );
        let connectors = &self.integrations.connectors;
        if action == "preview" {
            let registry = connectors.registry()?.clone();
            let id = field(msg, "server_id").to_owned();
            let spec = msg.get("spec").cloned();
            return tokio::task::spawn_blocking(move || {
                let digest = match spec {
                    Some(raw) => spec_digest(&id, &raw)?,
                    None => registry.stored_spec_digest(&id)?,
                };
                Ok(json!({"server_id":id,"spec_digest":digest}))
            })
            .await?;
        }
        let _guard = if read {
            None
        } else {
            Some(Admission::reserve(self, chat, peer, "")?)
        };
        let (root, namespace) = self.workspace(chat).await?;
        if msg["type"] == "mcp-v2:invoke" {
            let mut input = msg.clone();
            let object = input.as_object_mut().context("scope")?;
            let preview = object.remove("preview");
            let approved = object.remove("approved_invoke_digest");
            let digest = format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&json!({
                  "schema":"variant1.mcp-approval.v1","input":input,"workspace":namespace
                }))?)
            );
            if let Some(flag) = preview {
                ensure!(flag == true && approved.is_none(), "scope");
                return Ok(json!({"invoke_digest":digest}));
            }
            ensure!(
                approved.as_ref().and_then(Value::as_str) == Some(digest.as_str()),
                "scope"
            );
        }
        let pending = Pending(Cancellation::default());
        let grants = &self.integrations.grants;
        let server = field(msg, "server_id");
        if msg.get("credential_values").is_some() {
            ensure!(
                action == "connect" && msg["type"] == "mcp-v2:server",
                "scope"
            );
            let mut grant = grants.pending(chat, server, msg)?;
            let public = Value::Object(
                msg.as_object()
                    .context("scope")?
                    .iter()
                    .filter(|(key, _)| key.as_str() != "credential_values")
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            );
            let result = connectors
                .control_with_registration(chat, &root, &public, &pending.0, |row| {
                    grant.register(row)
                })
                .await?;
            grant.commit(&result)?;
            return Ok(result);
        }
        let result = connectors.control(chat, &root, msg, &pending.0).await?;
        if matches!(action, "disconnect" | "remove" | "connect" | "reconnect") {
            grants.revoke(chat, Some(server));
        }
        Ok(result)
    }
}

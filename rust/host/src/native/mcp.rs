use super::{field, Admission, Native, Peer};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use variant1_runtime::bridge::Cancellation;
use variant1_runtime::mcp_registry::spec_digest;

mod grants;
mod review;
pub(super) use grants::Grants;
pub(super) use review::Reviews;

struct Pending(Cancellation);
impl Drop for Pending {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl Native {
    pub(super) async fn mcp_control(
        self: &Arc<Self>,
        peer: &mut Peer,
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
                    "approved",
                    "review_id",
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
                        "approved",
                        "review_id",
                        "credential_values",
                    ],
                ),
                "reconnect" => (
                    false,
                    &[
                        "action",
                        "server_id",
                        "approved_spec_digest",
                        "approved",
                        "review_id",
                    ],
                ),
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
        let _guard = if read {
            None
        } else {
            Some(Admission::reserve(self, chat, peer, "")?)
        };
        let (root, namespace) = self.workspace(chat).await?;
        let mut reviewed = None;
        if matches!(action, "preview" | "connect" | "reconnect") {
            let scope = self.review_scope(chat, &peer.id).context("scope")?;
            let registry = connectors.registry()?.clone();
            let id = field(msg, "server_id").to_owned();
            ensure!(msg["server_id"] == id, "scope");
            let spec = msg.get("spec").cloned();
            let connect = spec.is_some();
            let (digest, stamp) = tokio::task::spawn_blocking(move || {
                let digest = match spec {
                    Some(raw) => spec_digest(&id, &raw)?,
                    None => registry.stored_spec_digest(&id)?,
                };
                Ok::<_, anyhow::Error>((digest, registry.registration_stamp(&id)?))
            })
            .await??;
            let subject = json!([
                "server",
                chat,
                namespace,
                msg["server_id"],
                connect,
                digest,
                stamp
            ]);
            if action == "preview" {
                let reply = json!({"server_id":msg["server_id"],"spec_digest":digest});
                if self.trial {
                    return Ok(reply);
                }
                return peer.mcp_reviews.issue(&subject, scope, reply);
            }
            ensure!(
                connect == (action == "connect") && msg["approved_spec_digest"] == digest,
                "scope"
            );
            peer.mcp_reviews
                .receipt_only(msg, &subject, &scope, false)?;
            reviewed = Some(stamp);
        } else if msg["type"] == "mcp-v2:invoke" {
            let scope = self.review_scope(chat, &peer.id).context("scope")?;
            let mut input = msg.clone();
            let object = input.as_object_mut().context("scope")?;
            let preview = object.remove("preview");
            let approved = object.remove("approved_invoke_digest");
            let ticket = object.remove("review_id");
            let decision = object.remove("approved");
            let digest = format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&json!({
                  "schema":"variant1.mcp-approval.v1","input":input,"workspace":namespace
                }))?)
            );
            let subject = json!(["invoke", digest]);
            let checking = preview.is_some();
            let receipt = if checking {
                ensure!(
                    preview == Some(json!(true))
                        && approved.is_none()
                        && ticket.is_none()
                        && decision.is_none(),
                    "scope"
                );
                false
            } else {
                ensure!(
                    approved.as_ref().and_then(Value::as_str) == Some(digest.as_str()),
                    "scope"
                );
                peer.mcp_reviews.receipt_only(msg, &subject, &scope, true)?
            };
            if checking || receipt {
                let api = connectors.clone();
                let owner = chat.to_owned();
                let prior = tokio::task::spawn_blocking(move || {
                    api.review_invocation(&owner, &root, &input, receipt)
                })
                .await??;
                if receipt {
                    return prior.context("MCP receipt unavailable");
                }
                return peer
                    .mcp_reviews
                    .issue(&subject, scope, json!({"invoke_digest":digest}));
            }
        } else if matches!(action, "disconnect" | "remove") {
            peer.mcp_reviews = Default::default();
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
                .control_with_registration(
                    chat,
                    &root,
                    &public,
                    &pending.0,
                    reviewed.as_ref(),
                    |row| grant.register(row),
                )
                .await?;
            grant.commit(&result)?;
            return Ok(result);
        }
        let result = connectors
            .control_with_registration(chat, &root, msg, &pending.0, reviewed.as_ref(), |_| Ok(()))
            .await?;
        if matches!(action, "disconnect" | "remove" | "connect" | "reconnect") {
            grants.revoke(chat, Some(server));
        }
        Ok(result)
    }
}

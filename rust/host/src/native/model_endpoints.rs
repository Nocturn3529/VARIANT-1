mod discovery;
mod edit;
mod form;
#[cfg(test)]
mod tests;

use super::{catalog::Catalog, credentials, field, send, Native, Peer};
use anyhow::{ensure, Result};
use form::Draft;
use serde_json::{json, Value};
use std::{fmt, sync::Arc};

const BAD_FORM: &str = "Check the endpoint name, URL, model and settings.";
const UNKNOWN: &str = "This endpoint is unavailable. Refresh the endpoint list.";
const NEW_ENDPOINT: &str = "Create a new endpoint to change the destination or API protocol.";
const NO_CREDENTIALS: &str = "Connect a credential store and enter a key for this endpoint.";
const FAILED: &str = "Endpoint settings are unavailable or changed. Refresh and try again.";

#[derive(Debug)]
struct Problem(&'static str);

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Problem {}

struct Request {
    operation: &'static str,
    request: String,
}

enum Action {
    List,
    Save(Draft),
    Validate(Draft),
    Activate(String),
    Remove(String),
}

impl Request {
    fn new(msg: &Value) -> Self {
        let operation = match field(msg, "type") {
            "cloud:custom-endpoints:list" => "list",
            "cloud:custom-endpoint:review" => "review",
            "cloud:custom-endpoint:apply" => "apply",
            "cloud:custom-endpoint:save" => "save",
            "cloud:custom-endpoint:validate" => "validate",
            "cloud:custom-endpoint:activate" => "activate",
            "cloud:custom-endpoint:remove" => "remove",
            _ => "unknown",
        };
        let mut request = field(msg, "request_id");
        if request.chars().count() > 512
            || request.chars().any(char::is_control)
            || [msg, &msg["endpoint"]].iter().any(|entry| {
                ["api_key", "key"].iter().any(|name| {
                    let secret = field(entry, name);
                    !secret.is_empty() && request.contains(secret)
                })
            })
        {
            request = "";
        }
        Self {
            operation,
            request: request.to_owned(),
        }
    }

    fn parse(&self, msg: &Value) -> Result<Action> {
        ensure!(
            msg.get("request_id")
                .is_none_or(|v| v.as_str() == Some(&self.request))
                && [
                    "session_id",
                    "chat_id",
                    "scope",
                    "account_id",
                    "credential_id"
                ]
                .iter()
                .all(|k| msg.get(k).is_none()),
            Problem(BAD_FORM)
        );
        let action = match self.operation {
            "list" => Action::List,
            "save" | "validate" => {
                let src = msg.get("endpoint").unwrap_or(msg);
                if msg.get("endpoint").is_some() {
                    ensure!(
                        msg.get("id").is_none_or(|id| id == &src["id"])
                            && msg.get("api_key").is_none(),
                        Problem(BAD_FORM)
                    );
                }
                let draft = Draft::parse(src, self.operation == "validate")?;
                if self.operation == "validate" {
                    Action::Validate(draft)
                } else {
                    Action::Save(draft)
                }
            }
            "activate" | "remove" => {
                let id = field(msg, "id");
                ensure!(
                    form::id(id)
                        && msg["id"] == id
                        && msg.get("endpoint").is_none()
                        && msg.get("api_key").is_none(),
                    Problem(BAD_FORM)
                );
                if self.operation == "activate" {
                    Action::Activate(id.to_owned())
                } else {
                    Action::Remove(id.to_owned())
                }
            }
            _ => anyhow::bail!(Problem(BAD_FORM)),
        };
        Ok(action)
    }

    fn reply(&self, kind: &str, mut content: Value) -> Value {
        if self.operation == "list" && kind == "list" {
            content["type"] = "cloud:custom-endpoints".into();
        } else {
            content["type"] = format!("cloud:custom-endpoint:{kind}").into();
            content["operation"] = self.operation.into();
        }
        content["request_id"] = self.request.clone().into();
        content
    }

    fn reject(&self, error: &anyhow::Error) -> Value {
        let message = error.downcast_ref::<Problem>().map_or(FAILED, |err| err.0);
        if self.operation == "validate" {
            self.reply(
                "validated",
                json!({"ok":false,"reachable":false,"models":[],"message":message}),
            )
        } else {
            self.reply("error", json!({"error":message}))
        }
    }
}

pub(super) fn endpoints(settings: &Value) -> Result<Value> {
    edit::list(settings)
}

impl Native {
    fn apply_endpoint(&self, action: Action) -> Result<(&'static str, Value)> {
        let catalog = &self.catalog;
        Ok(match action {
            Action::List => ("list", json!({"items":catalog.inspect_cloud(edit::list)?})),
            Action::Activate(id) => (
                "activated",
                json!({"endpoint":edit::activate(catalog, &id)?}),
            ),
            Action::Remove(id) => ("removed", edit::remove(catalog, &id)?),
            Action::Save(draft) => {
                let reserved = if draft.explicit {
                    Vec::new()
                } else {
                    self.store.reserved_custom_providers()?
                };
                (
                    "saved",
                    json!({"endpoint":edit::save(catalog,draft,&reserved)?}),
                )
            }
            Action::Validate(mut draft) => {
                catalog.inspect_cloud(|settings| edit::validate(settings, &mut draft))?;
                let mut names = draft.row["models"].take();
                let model = draft.row["model"].take();
                if model != "" {
                    let rows = names.as_array_mut().unwrap();
                    rows.retain(|value| value != &model);
                    rows.insert(0, model);
                }
                (
                    "validated",
                    json!({"ok":true,"reachable":null,"discovery_skipped":true,
                    "latency_ms":0,"base_url":draft.row["base_url"],"models":names,
                    "message":"Configuration is valid. Model discovery is disabled."}),
                )
            }
        })
    }

    pub(super) async fn model_endpoints(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let request = Request::new(msg);
        if matches!(request.operation, "apply" | "review") {
            return edit::review::handle(self, peer, msg, request).await;
        }
        if peer.pinned.is_some() {
            let denied = Problem("Manage custom endpoints in the main window.");
            return send(&peer.out, request.reject(&denied.into())).await;
        }
        let action = match request.parse(msg) {
            Ok(Action::Validate(draft)) if draft.discover => {
                return self.discover_models(peer, request, draft, msg).await
            }
            Ok(action) => action,
            Err(error) => return send(&peer.out, request.reject(&error)).await,
        };
        let host = self.clone();
        let result = tokio::task::spawn_blocking(move || host.apply_endpoint(action)).await?;
        let (kind, content) = match result {
            Ok(result) => result,
            Err(err) => return send(&peer.out, request.reject(&err)).await,
        };
        let publish = matches!(kind, "saved" | "activated" | "removed");
        let sent = send(&peer.out, request.reply(kind, content)).await;
        if publish {
            let status = self.model_configuration().await?;
            self.notify("", status.clone(), Some(&peer.id));
            sent?;
            send(&peer.out, status).await?;
            return Ok(());
        }
        sent
    }
}

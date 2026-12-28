mod pool;
mod provider;
pub(super) mod review;

use super::{field, send, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::Arc;
use variant1_host::credentials::{subscription, CredentialStore};
use zeroize::Zeroizing;

const INVALID: &str = "Invalid model credential change.";
const FAILED: &str = "Credential settings unavailable or changed. Refresh and try again.";

struct Request {
    provider: String,
    request: String,
    operation: &'static str,
    expected: Option<u64>,
}

enum Change {
    List,
    Save {
        secret: Zeroizing<String>,
        label: String,
        local_label: Option<String>,
        priority: Option<i64>,
        base: Option<String>,
        replace: bool,
    },
    Clear,
    Remove(String),
    Enable(String, bool),
    Priority(String, i64),
    Strategy(String),
}

fn public_text(text: &str, msg: &Value, limit: usize) -> String {
    if text.chars().count() > limit
        || text.chars().any(char::is_control)
        || ["secret", "key"].iter().any(|name| {
            let key = field(msg, name);
            !key.is_empty() && text.contains(key)
        })
    {
        String::new()
    } else {
        text.to_owned()
    }
}

fn priority(value: &Value) -> Result<i64> {
    value
        .as_i64()
        .filter(|n| (-10000..=10000).contains(n))
        .context(INVALID)
}

impl Request {
    fn new(msg: &Value) -> Self {
        let provider = public_text(field(msg, "provider"), msg, 80);
        Self {
            provider: provider::canonical(&provider).unwrap_or_default(),
            request: public_text(field(msg, "request_id"), msg, 128),
            operation: match field(msg, "type") {
                "cloud:credential:apply" => review::operation(msg),
                "cloud:credential:list" => "list",
                "cloud:credential:set" => "set",
                "cloud:credential:add" => "add",
                "cloud:credential:clear" => "clear",
                "cloud:credential:remove" => "remove",
                "cloud:credential:enable" => "enable",
                "cloud:credential:priority:set" => "priority",
                "cloud:credential:strategy:set" => "strategy",
                _ => "unknown",
            },
            expected: msg["expected_revision"].as_u64(),
        }
    }

    fn change(&self, msg: &Value) -> Result<Change> {
        ensure!(
            !self.provider.is_empty()
                && msg
                    .get("request_id")
                    .is_none_or(|v| v.as_str() == Some(&self.request))
                && (msg.get("expected_revision").is_none() || self.expected.is_some())
                && [
                    "session_id",
                    "chat_id",
                    "id",
                    "scope",
                    "account_id",
                    "model",
                    "provider_options"
                ]
                .iter()
                .all(|s| msg.get(s).is_none()),
            INVALID
        );
        let id = || {
            let id = field(msg, "credential_id");
            ensure!(provider::id(id) && msg["credential_id"] == id, INVALID);
            Ok::<_, anyhow::Error>(id.to_owned())
        };
        Ok(match self.operation {
            "list" => Change::List,
            "set" | "add" => {
                let secret = match (msg.get("key"), msg.get("secret")) {
                    (Some(Value::String(key)), None) | (None, Some(Value::String(key))) => {
                        key.trim()
                    }
                    _ => anyhow::bail!(INVALID),
                };
                ensure!(
                    !secret.is_empty()
                        && secret.chars().count() <= 65536
                        && !secret.chars().any(char::is_control),
                    INVALID
                );
                let replace = self.operation == "set";
                let label = field(msg, "label");
                ensure!(
                    msg.get("label").is_none_or(Value::is_string)
                        && public_text(label, msg, 80) == label,
                    INVALID
                );
                let priority = if replace {
                    Some(0)
                } else {
                    msg.get("priority").map(priority).transpose()?
                };
                let base = msg
                    .get("base_url")
                    .map(|v| v.as_str().map(str::to_owned).context(INVALID))
                    .transpose()?;
                Change::Save {
                    secret: Zeroizing::new(secret.to_owned()),
                    label: label.to_owned(),
                    local_label: review::requested_label(msg)?,
                    priority,
                    base,
                    replace,
                }
            }
            "clear" => Change::Clear,
            "remove" => Change::Remove(id()?),
            "enable" => Change::Enable(id()?, msg["enabled"].as_bool().context(INVALID)?),
            "priority" => Change::Priority(id()?, priority(&msg["priority"])?),
            "strategy" => {
                let strategy = field(msg, "strategy");
                ensure!(matches!(strategy, "priority" | "round_robin"), INVALID);
                Change::Strategy(strategy.to_owned())
            }
            _ => anyhow::bail!(INVALID),
        })
    }

    fn reply(&self, status: &str) -> Value {
        json!({"type":format!("cloud:credential:{status}"),"provider":self.provider,
            "request_id":self.request,"operation":self.operation})
    }

    fn reject(&self, error: &str) -> Value {
        let mut reply = self.reply("rejected");
        reply["error"] = error.into();
        reply
    }
}

pub(super) fn account(settings: &Value, name: &str) -> Result<(String, Value)> {
    let details = pool::snapshot(settings, name, "")?;
    Ok((
        provider::target(settings, name).unwrap_or_default(),
        details,
    ))
}

pub(super) fn endpoint_status(settings: &Value, provider: &str) -> Result<(String, usize)> {
    let destination = provider::target(settings, provider)?;
    let entries = pool::snapshot(settings, provider, "")?;
    Ok((
        destination,
        entries["items"].as_array().context(INVALID)?.len(),
    ))
}

pub(super) fn clear_endpoint_key(
    settings: &mut Value,
    provider: &str,
    store: &CredentialStore,
) -> Result<()> {
    let request = Request {
        provider: provider.to_owned(),
        operation: "clear",
        request: String::new(),
        expected: None,
    };
    pool::edit(settings, &request, &Change::Clear, store)?;
    Ok(())
}

pub(super) fn replace_endpoint_key(
    settings: &mut Value,
    provider: &str,
    secret: Zeroizing<String>,
    label: &str,
    store: &CredentialStore,
) -> Result<()> {
    let request = Request {
        provider: provider.to_owned(),
        operation: "set",
        request: String::new(),
        expected: None,
    };
    let change = Change::Save {
        secret,
        label: String::new(),
        local_label: None,
        priority: Some(0),
        base: None,
        replace: true,
    };
    pool::edit(settings, &request, &change, store)?;
    settings["cloud"]["credential_pools"][provider][0]["label"] = label.into();
    Ok(())
}

impl Native {
    fn edit_credentials(
        &self,
        request: &Request,
        change: &Change,
        review: Option<&review::Review>,
    ) -> Result<(Value, Option<Value>)> {
        let catalog = &self.catalog;
        let key = catalog.credential_path();
        ensure!(
            key.is_none_or(|p| p.symlink_metadata().is_ok_and(|m| m.is_file())),
            FAILED
        );
        if matches!(change, Change::List) {
            let snapshot = catalog.inspect_cloud(|settings| {
                pool::snapshot(settings, &request.provider, &request.request)
            })?;
            return Ok((snapshot, None));
        }
        let key = key.context(FAILED)?;
        let (mut accepted, items) = catalog.update_cloud(|settings| {
            let store = CredentialStore::open(key)?;
            let cloud = &settings["cloud"];
            let dormant = subscription::xai_key_setup(cloud, &request.provider);
            if request.provider == "xai" {
                ensure!(
                    !subscription::xai_has_record(cloud)
                        && (subscription::permits_key(cloud, "xai") || dormant && review.is_some()),
                    FAILED
                );
            }
            if let Some(review) = review {
                review.verify(settings, key, request, change)?;
            }
            let result = pool::edit(settings, request, change, &store)?;
            if dormant && matches!(change, Change::Save { replace: true, .. }) {
                if let Some(records) = settings["cloud"]["oauth"].as_object_mut() {
                    records.remove("xai");
                }
                settings["cloud"]["xai_credential_policy"] = subscription::XAI_PER_CHAT.into();
            }
            Ok(result)
        })?;
        if self.speech.refresh_credentials().is_err() {
            accepted["speech_refresh"] = "unavailable".into();
        }
        Ok((accepted, Some(items)))
    }

    pub(super) async fn credentials(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let request = Request::new(msg);
        if peer.pinned.is_some() {
            return send(
                &peer.out,
                request.reject("Manage model credentials in the main window."),
            )
            .await;
        }
        let Ok(review) = review::Review::read(msg, &request) else {
            return send(&peer.out, request.reject(INVALID)).await;
        };
        let Ok(change) = request.change(msg) else {
            return send(&peer.out, request.reject(INVALID)).await;
        };
        let failed = request.reject(FAILED);
        let host = self.clone();
        let result = tokio::task::spawn_blocking(move || {
            host.edit_credentials(&request, &change, review.as_ref())
        })
        .await;
        let Ok(Ok((reply, items))) = result else {
            return send(&peer.out, failed).await;
        };
        send(&peer.out, reply).await?;
        if let Some(items) = items {
            send(&peer.out, items).await?;
            self.read_settings(peer, &json!({"type":"config:get"}))
                .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

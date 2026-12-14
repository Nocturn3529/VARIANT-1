mod account;
pub(super) mod hub;
mod records;
mod review;
pub(super) use review::KeyReview;

use super::{catalog::document, field, send, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{fmt, sync::Arc};
use zeroize::Zeroizing;

const FAILED: &str = "The service setting could not be updated. Refresh and try again.";

#[derive(Debug)]
struct Conflict;

impl fmt::Display for Conflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("This credential changed. Refresh and review it before saving.")
    }
}
impl std::error::Error for Conflict {}

#[derive(Debug)]
struct Invalid(&'static str);
impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Invalid {}

fn request_id(msg: &Value) -> &str {
    let request = field(msg, "request_id");
    if request.len() > 256
        || msg["request_id"] != request
        || request.chars().any(char::is_control)
        || ["key", "api_key", "secret", "token"].iter().any(|k| {
            let key = field(msg, k);
            !key.is_empty() && request.contains(key)
        })
    {
        ""
    } else {
        request
    }
}

fn problem(error: &anyhow::Error) -> Value {
    if error.is::<Conflict>() {
        json!({"code":"revision_conflict","message":Conflict.to_string()})
    } else if let Some(Invalid(reason)) = error.downcast_ref::<Invalid>() {
        json!({"code":"invalid_service_setting","message":reason})
    } else {
        json!({"code":"service_setting_failed","message":FAILED})
    }
}

fn with_key_access(
    host: &Native,
    service: &str,
    provider: &str,
    write: impl FnOnce() -> Result<()>,
) -> Result<()> {
    if service != "browser" {
        return write();
    }
    host.browser.external.with_idle_keys(|idle| {
        ensure!(idle.contains(&provider), Conflict);
        write()
    })
}

struct Change {
    service: String,
    provider: String,
    expected: String,
    key: Option<Zeroizing<String>>,
}

impl Change {
    fn from_msg(msg: &Value, op: &str, rows: &[Value]) -> Result<Self> {
        let invalid = "Choose a service that accepts an API key.";
        let row = rows
            .iter()
            .find(|row| row["service"] == msg["service"] && row["provider"] == msg["provider"])
            .context(Invalid(invalid))?;
        if row["service"] == "browser" {
            ensure!(row["editable"] == true, Conflict);
        }
        ensure!(row["editable"] == true, Invalid(invalid));
        ensure!(row["revision"] == msg["expected_revision"], Conflict);
        let key = if op == "set" {
            let value = msg["key"].as_str().context(Invalid("Enter an API key."))?;
            ensure!(value.chars().count() <= 65536, Invalid("Enter an API key."));
            let value = value.trim();
            ensure!(
                !value.is_empty() && !value.chars().any(char::is_control),
                Invalid("Enter an API key.")
            );
            if row["service"] == "web" {
                ensure!(
                    value.len() <= 8192 && value.bytes().all(|b| b.is_ascii_graphic()),
                    Invalid("Enter an API key.")
                );
            }
            Some(Zeroizing::new(value.to_owned()))
        } else {
            ensure!(op == "clear", Invalid(invalid));
            None
        };
        Ok(Self {
            service: field(row, "service").to_owned(),
            provider: field(row, "provider").to_owned(),
            expected: field(row, "revision").to_owned(),
            key,
        })
    }

    fn apply(self, host: &Native) -> Result<()> {
        let Self {
            service,
            provider,
            expected,
            key,
        } = self;
        let verify = |settings: &Value, account: bool| {
            records::compare(settings, &service, &provider, &expected, account)
        };
        let web = &host.integrations.search;
        match service.as_str() {
            "web" => web.service_credential(provider.clone(), key, |s, _, _| verify(s, false)),
            "stt" | "tts" => host.speech.service_credential(
                &service,
                &provider,
                key.as_ref().map(|v| v.as_str()),
                verify,
            ),
            "browser" | "models" => with_key_access(host, &service, &provider, || {
                let (dir, selector) = web.service_storage();
                let writer = host.catalog.settings_writer();
                let _serial = writer.lock().ok().context(FAILED)?;
                document::update(dir, |settings| {
                    records::fixed_edit(
                        settings,
                        selector.context(FAILED)?,
                        &service,
                        &provider,
                        &expected,
                        key.as_ref().map(|v| v.as_str()),
                        |_, _| Ok(()),
                    )
                })
            }),
            _ => anyhow::bail!(Invalid("Unsupported credential operation.")),
        }
    }
}

impl Native {
    async fn service_rows(self: &Arc<Self>) -> Result<Vec<Value>> {
        let voice = self.speech.state().await?;
        let gateway = self
            .messaging
            .gateway
            .handle(&json!({"type":"messaging:get"}), false)
            .await
            .unwrap_or_default()
            .into_iter()
            .find(|v| v["type"] == "messaging:gateway")
            .unwrap_or_default();
        let host = self.clone();
        tokio::task::spawn_blocking(move || {
            let web = &host.integrations.search;
            let mut rows = records::definitions(&web.public_status(), &voice, &gateway)?;
            let idle = host.browser.external.idle_keys();
            for row in &mut rows {
                if row["service"] == "browser" && !idle.contains(&field(row, "provider")) {
                    row["editable"] = false.into();
                }
            }
            let (dir, key) = web.service_storage();
            let writer = host.catalog.settings_writer();
            let _serial = writer.lock().ok().context(FAILED)?;
            document::inspect(dir, |settings| {
                rows.into_iter()
                    .map(|row| records::project(settings, key, row))
                    .collect()
            })
        })
        .await?
    }

    async fn service_result(self: &Arc<Self>, peer: &Peer, msg: &Value, op: &str) -> Result<Value> {
        ensure!(
            peer.pinned.is_none(),
            Invalid("Manage service settings in the main window.")
        );
        ensure!(
            !request_id(msg).is_empty(),
            Invalid("A request ID is required.")
        );
        ensure!(
            msg.as_object().context(FAILED)?.keys().all(|k| matches!(
                k.as_str(),
                "type" | "request_id"
            ) || op != "get"
                && matches!(k.as_str(), "service" | "provider" | "expected_revision")
                || op == "set" && k == "key"),
            Invalid("Unsupported credential operation.")
        );
        let rows = self.service_rows().await?;
        if op == "get" {
            return Ok(json!({"items":rows}));
        }
        let change = Change::from_msg(msg, op, &rows)?;
        let host = self.clone();
        tokio::task::spawn_blocking(move || change.apply(&host)).await??;
        let item = self
            .service_rows()
            .await?
            .into_iter()
            .find(|row| row["service"] == msg["service"] && row["provider"] == msg["provider"])
            .context(FAILED)?;
        Ok(json!({"item":item}))
    }

    pub(super) async fn service_settings(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let op = match field(msg, "type") {
            "cloud:provider:check" => return self.provider_check(peer, msg).await,
            "service-settings:get" => "get",
            "service-settings:set" => "set",
            "service-settings:clear" => "clear",
            _ => anyhow::bail!(FAILED),
        };
        let mut response = json!({"type":"service-settings:result","operation":op,"request_id":request_id(msg),"ok":false});
        match self.service_result(peer, msg, op).await {
            Ok(result) => {
                response["ok"] = true.into();
                response["result"] = result;
            }
            Err(error) => response["error"] = problem(&error),
        }
        send(&peer.out, response).await
    }
}

pub(super) fn model_hub_token(web: &super::web::Web) -> Result<Option<String>> {
    let (directory, key) = web.service_storage();
    let Some(key) = key else { return Ok(None) };
    document::inspect(directory, |settings| records::models(settings, key))
}

pub(super) fn node_token(web: &super::web::Web, id: &str, base: &str) -> Result<Option<String>> {
    let (directory, key) = web.service_storage();
    let Some(key) = key else { return Ok(None) };
    document::inspect(directory, |settings| records::node(settings, key, id, base))
}

pub(super) fn browser_lookup(
    web: &super::web::Web,
) -> Option<variant1_runtime::browser::CredentialLookup> {
    let (directory, key) = web.service_storage();
    let dir = directory.to_owned();
    let key = key?.to_owned();
    Some(Arc::new(move |provider, origin| {
        document::inspect(&dir, |settings| {
            records::browser(settings, &key, provider, origin)
        })
    }))
}

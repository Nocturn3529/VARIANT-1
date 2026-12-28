use super::super::credentials;
use super::{
    ensure, field, json, request_id, send, Arc, Context, Native, Peer, Result, Value, FAILED,
};
use std::time::{SystemTime, UNIX_EPOCH};
use variant1_host::credentials::subscription;
use variant1_host::models::{ChatProfile, DesktopProvider, Discovery, ModelAccess, ModelCatalog};

fn connection(state: &str, detail: &str) -> Value {
    let checked = if state == "unchecked" {
        0.0
    } else {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64()
    };
    json!({"state":state,"detail":detail,"checked_at":checked})
}

fn unchecked() -> Value {
    connection(
        "unchecked",
        "Check the connection to verify current access.",
    )
}

fn unavailable() -> Value {
    connection(
        "unavailable",
        "Connection check failed. Reconnect the account or check its desktop service.",
    )
}

fn provider_id(msg: &Value) -> String {
    let value = field(msg, "provider");
    if msg["provider"] != value
        || ["key", "api_key", "secret", "token"].iter().any(|name| {
            let key = field(msg, name);
            !key.is_empty() && value.contains(key)
        })
    {
        return String::new();
    }
    if value.starts_with("custom-")
        && (8..=80).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return value.to_owned();
    }
    ChatProfile::builtin_providers()
        .chain(ChatProfile::subscription_providers())
        .chain(DesktopProvider::all().map(DesktopProvider::id))
        .chain(["google-antigravity"])
        .find(|name| name.eq_ignore_ascii_case(value))
        .unwrap_or("")
        .to_owned()
}

fn listing_owner(settings: &Value, provider: &str) -> Option<String> {
    let cloud = &settings["cloud"];
    let row = &cloud["oauth"][provider];
    let at = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    if !subscription::editable(cloud, provider)
        || !subscription::active(provider, row, at)
        || cloud["provider_options"][provider]
            .get("discover_models")
            .is_some_and(|v| v != true)
    {
        return None;
    }
    subscription::principal(provider, row)
}

// A list request can disclose a workspace key. Bind it to the exact pool
// and destination the user just reviewed, including changes across restarts.
fn reviewed_go_listing(
    settings: &Value,
    selector: &std::path::Path,
    revision: Option<u64>,
    guard: Option<&str>,
) -> Result<()> {
    let (base, view) = credentials::account(settings, "opencode-go")?;
    if revision.is_none() && guard.is_none() {
        // An existing local fixture can list from its exact loopback
        // destination. Production Go always requires a fresh key review.
        ensure!(
            ChatProfile::builtin_loopback("opencode-go", "models", &base).is_ok(),
            FAILED
        );
        return Ok(());
    }
    let offer = credentials::review::offer(settings, "opencode-go", selector, &view)?;
    ensure!(
        offer["base_url"] == base
            && offer["count"].as_u64().is_some_and(|n| n > 0)
            && offer["revision"] == revision.context(FAILED)?
            && offer["guard"] == guard.context(FAILED)?,
        FAILED
    );
    Ok(())
}

#[test]
fn go_listing_checks_the_entire_pool_before_using_any_key() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let selector = dir.path().join("fixture");
    let id = "opencode-go";
    let base = "https://opencode.ai/inference/go";
    let mut settings = json!({"cloud":{"credential_revisions":{(id):4},
        "credential_pools":{(id):[{"id":"one","secret":"synthetic","base_url":base}]}}});
    let (_, view) = credentials::account(&settings, id)?;
    let offer = credentials::review::offer(&settings, id, &selector, &view)?;
    let guard = offer["guard"].as_str();
    assert!(reviewed_go_listing(&settings, &selector, None, None).is_err());
    assert!(reviewed_go_listing(&settings, &selector, Some(3), guard).is_err());
    reviewed_go_listing(&settings, &selector, Some(4), guard)?;
    settings["cloud"]["credential_pools"][id][0]["secret"] = "different".into();
    assert!(reviewed_go_listing(&settings, &selector, Some(4), guard).is_err());
    Ok(())
}

impl Native {
    fn prepare_account_check(
        &self,
        settings: &Value,
        provider: &str,
        revision: Option<u64>,
    ) -> Result<Discovery> {
        if let Some(helper) = DesktopProvider::named(provider) {
            if helper == DesktopProvider::LmStudio {
                ensure!(
                    helper.uses_key(&settings["cloud"]) == revision.is_some(),
                    FAILED
                );
                if let Some(revision) = revision {
                    return self.catalog.desktop_check(settings, revision);
                }
            }
            return Ok(Discovery::desktop(settings, helper)?);
        }
        if subscription::available(&settings["cloud"], provider) {
            return self.catalog.subscription_check(settings, provider);
        }
        let selector = self.catalog.credential_path();
        if !provider.starts_with("custom-") {
            return Ok(ModelAccess::builtin_discovery(
                settings, selector, provider,
            )?);
        }
        let cloud = &settings["cloud"];
        let row = cloud["custom_endpoints"]
            .as_array()
            .context(FAILED)?
            .iter()
            .find(|r| r["id"] == provider)
            .context(FAILED)?;
        ensure!(
            row["discover_models"] == true
                && cloud["provider_options"][provider]
                    .get("discover_models")
                    .is_none_or(|flag| flag == true)
                && cloud
                    .get("retired_custom_endpoint_ids")
                    .is_none_or(|v| v.is_object()
                        && v.get(ModelCatalog::endpoint_fingerprint(provider))
                            .is_none()),
            FAILED
        );
        let (base, _) = credentials::endpoint_status(settings, provider)?;
        if ["keys", "credential_pools", "oauth"]
            .iter()
            .any(|k| cloud[k].get(provider).is_some())
        {
            return Ok(ModelAccess::custom_discovery(
                settings,
                selector.context(FAILED)?,
                provider,
                &base,
            )?);
        }
        let model = std::iter::once(&row["model"])
            .chain(row["models"].as_array().into_iter().flatten().take(500))
            .filter_map(Value::as_str)
            .find(|s| !s.trim().is_empty())
            .context(FAILED)?;
        let profile = ChatProfile::custom(settings, provider, model)?;
        ensure!(profile.base_url() == base, FAILED);
        Ok(Discovery::loopback(profile, None)?)
    }

    async fn account_check(
        self: &Arc<Self>,
        provider: String,
        revision: Option<u64>,
        guard: Option<String>,
        out: tokio::sync::mpsc::Sender<Value>,
    ) -> Result<Value> {
        let helper = DesktopProvider::named(&provider);
        let go = provider == "opencode-go";
        let epoch = self.catalog.model_generation();
        let selected = self.catalog.inspect_cloud(|settings| {
            if provider == subscription::google::PROVIDER {
                ensure!(
                    revision.is_some()
                        && revision == subscription::revision(&settings["cloud"], &provider)
                        && self.catalog.google().is_some(),
                    FAILED
                );
            }
            if go {
                ensure!(
                    !subscription::available(&settings["cloud"], &provider),
                    FAILED
                );
            } else if helper.is_none() && revision.is_some() {
                ensure!(
                    revision == subscription::revision(&settings["cloud"], &provider)
                        && subscription::available(&settings["cloud"], &provider),
                    FAILED
                );
            }
            Ok(subscription::available(&settings["cloud"], &provider)
                .then(|| listing_owner(settings, &provider)))
        })?;
        let owner = match selected {
            Some(None) => return Ok(unchecked()),
            Some(Some(owner)) => {
                self.refresh_account(&provider, &epoch).await?;
                Some(owner)
            }
            None => None,
        };
        let host = self.clone();
        let (request, mut check) = tokio::task::spawn_blocking(move || {
            host.catalog.inspect_cloud(|settings| {
                if go {
                    reviewed_go_listing(
                        settings,
                        host.catalog.credential_path().context(FAILED)?,
                        revision,
                        guard.as_deref(),
                    )?;
                }
                ensure!(
                    subscription::available(&settings["cloud"], &provider) == owner.is_some()
                        && (owner.is_none() || listing_owner(settings, &provider) == owner)
                        && (helper.is_some()
                            || go
                            || revision.is_none()
                            || revision == subscription::revision(&settings["cloud"], &provider)),
                    FAILED
                );
                let request = host.prepare_account_check(settings, &provider, revision)?;
                Ok((request, host.catalog.begin_probe(&provider)?))
            })
        })
        .await??;
        if out.is_closed() || !self.catalog.current_probe(&check) {
            return Ok(unchecked());
        }
        let (response, session) = request.fetch_reviewed().await;
        check.lmstudio = session;
        let definitive = response.models.is_some() || matches!(response.status, 401 | 403 | 404);
        let status = if response.models.is_some_and(|names| !names.is_empty()) {
            if go {
                connection(
                    "ready",
                    "Go models listed. Plan coverage, balance and inference have not been checked.",
                )
            } else if helper.is_some() {
                connection("service_ready","Desktop helper and model listing checked. Individual model inference has not been tested.")
            } else {
                connection("ready","Service and model listing checked. Individual model inference has not been tested.")
            }
        } else {
            unavailable()
        };
        let host = self.clone();
        tokio::task::spawn_blocking(move || {
            if host
                .catalog
                .finish_probe(
                    check,
                    response.details,
                    &status,
                    || !out.is_closed(),
                    definitive.then_some(&host.store),
                )
                .is_err()
            {
                return unchecked();
            }
            status
        })
        .await
        .map_err(Into::into)
    }

    pub(super) async fn provider_check(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let id = request_id(msg);
        let id = if id.len() <= 128 { id } else { "" };
        let provider = provider_id(msg);
        let mut reply = json!({"type":"cloud:provider:checked","provider":provider,"request_id":id,"connection":unchecked()});
        let helper = DesktopProvider::named(&provider);
        let revision = msg.get("expected_revision").and_then(Value::as_u64);
        let guard = msg.get("expected_guard").and_then(Value::as_str);
        if peer.pinned.is_some()
            || id.is_empty()
            || provider.is_empty()
            || !msg.as_object().is_some_and(|value| {
                if provider == "opencode-go" {
                    msg["provider"] == provider
                        && (value.len() == 3
                            || (value.len() == 5
                                && revision.is_some()
                                && guard.is_some_and(|s| s.len() == 64)))
                } else if provider == subscription::google::PROVIDER {
                    value.len() == 5
                        && msg["provider"] == provider
                        && revision.is_some()
                        && self
                            .catalog
                            .google()
                            .is_some_and(|g| msg["expected_client_id"] == g.id())
                } else if helper.is_some() {
                    msg["provider"] == provider
                        && msg["check_desktop"] == true
                        && (value.len() == 4
                            || (helper == Some(DesktopProvider::LmStudio)
                                && value.len() == 6
                                && msg["use_saved_key"] == true
                                && revision.is_some()))
                } else {
                    value.len() == 3
                        || (value.len() == 4
                            && revision.is_some()
                            && msg["provider"] == provider
                            && (provider == "xai"
                                || ChatProfile::subscription_base(&provider).is_some()))
                }
            })
        {
            return send(&peer.out, reply).await;
        }
        if helper.is_none()
            && !provider.starts_with("custom-")
            && ChatProfile::builtin_base(&provider).is_none()
            && ChatProfile::subscription_base(&provider).is_none()
        {
            reply["connection"]=connection("unchecked","This account requires a desktop helper or sign-in method that is unavailable in this host.");
            return send(&peer.out, reply).await;
        }
        let Ok(permit) = self.waiters.clone().try_acquire_owned() else {
            return send(&peer.out, reply).await;
        };
        let host = self.clone();
        let guard = guard.map(str::to_owned);
        let out = peer.out.clone();
        let mut stop = self.stopping.subscribe();
        tokio::spawn(async move {
            let _permit = permit;
            let result = tokio::select! {
                biased;
                _=stop.wait_for(|v|*v)=>return,
                _=out.closed()=>return,
                result=host.account_check(provider,revision,guard,out.clone())=>result,
            };
            reply["connection"] = result.unwrap_or_else(|_| unavailable());
            let _ = send(&out, reply).await;
        });
        Ok(())
    }
}

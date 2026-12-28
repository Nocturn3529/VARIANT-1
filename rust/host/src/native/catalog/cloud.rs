use super::{
    build, document, field, Catalog, ChatClient, ChatProfile, ModelAccess, ModelCatalog,
    RequestPolicy,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use variant1_host::{
    credentials::subscription,
    models::{DesktopProvider, DesktopSession},
};

fn binding(settings: &Value) -> Result<[u8; 32]> {
    let cloud = &settings["cloud"];
    let mut stamp = Sha256::new();
    for section in [
        "keys",
        "credential_pools",
        "credential_revisions",
        "pool_cursors",
        "pool_strategies",
        "provider_options",
        "oauth",
    ] {
        if let Some(entries) = cloud[section].as_object() {
            for (provider, value) in entries {
                if !provider.starts_with("service-") {
                    serde_json::to_writer(&mut stamp, &(section, provider, value))?;
                }
            }
        } else if !cloud[section].is_null() {
            serde_json::to_writer(&mut stamp, &(section, &cloud[section]))?;
        }
    }
    serde_json::to_writer(
        &mut stamp,
        &[
            &cloud["xai_credential_policy"],
            &cloud["custom_endpoints"],
            &cloud["retired_custom_endpoint_ids"],
            &cloud["context_windows"],
            &settings["action_surface"]["support_matrix"],
            &settings["astb"]["support_matrix"],
        ],
    )?;
    Ok(stamp.finalize().into())
}

fn selection(settings: &Value) -> Result<[u8; 32]> {
    let mut stamp = Sha256::new();
    serde_json::to_writer(&mut stamp, &settings["mode"])?;
    if let Some(cloud) = settings["cloud"].as_object() {
        for (field, value) in cloud {
            if matches!(field.as_str(), "provider" | "model" | "fallback_chain")
                || field.ends_with("_model") && !field.starts_with("service-")
            {
                serde_json::to_writer(&mut stamp, &(field, value))?;
            }
        }
    }
    Ok(stamp.finalize().into())
}

fn unconfigured_local(settings: &Value) -> bool {
    if let Some(local) = settings.get("local") {
        if !local.is_object()
            || local.get("autostart").is_some_and(|v| v != true)
            || ["model", "mmproj"]
                .iter()
                .any(|key| local.get(key).is_some_and(|v| v != ""))
        {
            return false;
        }
    }
    let Some(inference) = settings.get("inference") else {
        return true;
    };
    inference.is_object()
        && inference.get("runtime").is_none_or(|v| {
            v.as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("llamacpp"))
        })
        && inference.get("runtimes").is_none_or(|rows| {
            rows.is_object()
                && rows
                    .get("llamacpp")
                    .is_none_or(|row| row.as_object().is_some_and(|v| v.is_empty()))
        })
}

fn fallback(settings: &Value, models: &ModelCatalog) -> Option<Value> {
    if !unconfigured_local(settings) {
        return None;
    }
    let cloud = &settings["cloud"];
    let selected = field(cloud, "provider");
    let account = selected.trim().to_ascii_lowercase();
    if subscription::supported(&account)
        || account == "google-antigravity"
        || subscription::xai_restricted(cloud, selected)
    {
        return None;
    }
    let mut registered = ChatProfile::builtin_providers()
        .chain(ChatProfile::subscription_providers())
        .collect::<Vec<_>>();
    registered.sort_unstable();
    std::iter::once(selected)
        .chain(
            cloud["fallback_chain"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str),
        )
        .chain(registered)
        .find_map(|name| {
            let id = ChatProfile::builtin_providers()
                .chain(ChatProfile::subscription_providers())
                .find(|id| id.eq_ignore_ascii_case(name.trim()))?;
            if subscription::chat_scoped(id) || subscription::xai_restricted(cloud, id) {
                return None;
            }
            let named = field(cloud, &format!("{id}_model"));
            let model = if named.is_empty() && selected == id {
                field(cloud, "model")
            } else {
                named
            };
            models.normalized_route(&json!({"mode":"cloud","provider":id,"model":model}))
        })
}

#[derive(Clone)]
pub(super) struct Generation {
    pub(super) access: Option<Arc<ModelAccess>>,
    pub(super) models: Arc<ModelCatalog>,
    pub(super) authority: Arc<ModelCatalog>,
    pub(super) stamps: Arc<BTreeMap<String, String>>,
    pub(super) reported: Arc<BTreeMap<String, Vec<Value>>>,
    pub(super) connections: Arc<BTreeMap<String, Value>>,
    pub(super) client: ChatClient,
    pub(super) lmstudio: Option<DesktopSession>,
    pub(super) configured: Value,
    xai_per_chat: bool,
    go_listing_available: bool,
    fallback: Option<Value>,
    pub(super) policy: RequestPolicy,
    binding: [u8; 32],
    selection: [u8; 32],
}

// Discovery results are intentionally process-local. Keep only a hint about
// the key pool in this generation, so opening the picker needs no remote read.
// A listing still requires a fresh review of its destination, guard and revision.
fn go_listing_available(settings: &Value) -> bool {
    let id = "opencode-go";
    if !ModelAccess::permits_shared_key(&settings["cloud"], id)
        || settings["cloud"]["provider_options"][id]["discover_models"] == false
    {
        return false;
    }
    let Ok((base, view)) = crate::native::credentials::account(settings, id) else {
        return false;
    };
    ChatProfile::builtin_base(id) == Some(base.as_str())
        && view["items"].as_array().is_some_and(|items| {
            items
                .iter()
                .all(|row| row["base_url"] == base && row["status"] != "invalid")
                && items
                    .iter()
                    .any(|row| row["enabled"] == true && row["status"] == "ready")
        })
}

impl Generation {
    pub(super) fn chat_scoped(&self, provider: &str) -> bool {
        subscription::chat_scoped(provider)
            || self.xai_per_chat && provider.trim().eq_ignore_ascii_case("xai")
    }

    pub(super) fn new_chat_fallback(&self, catalog: &Catalog) -> Option<Value> {
        let route = self.fallback.as_ref()?;
        let settings = document::load(&catalog.dir).ok()?;
        (unconfigured_local(&settings)
            && super::local::digest(&settings).ok()? == *catalog.local_settings.lock().ok()?
            && selection(&settings).ok()? == self.selection
            && binding(&settings).ok()? == self.binding)
            .then(|| route.clone())
    }

    pub(super) fn load(
        settings: &Value,
        key: Option<&Path>,
        google: Option<&subscription::google::Source>,
    ) -> Result<Self> {
        let access = key
            .map(|p| ModelAccess::with_google(settings, p, google))
            .transpose()?
            .map(Arc::new);
        let models = Arc::new(build(settings, access.as_deref())?);
        let client = match &access {
            Some(access) => access.client()?,
            None => ChatClient::loopback()?,
        };
        let configured = if settings["mode"] == "local" || settings.get("mode").is_none() {
            json!({"mode":"local"})
        } else {
            models.default.clone()
        };
        Ok(Self {
            xai_per_chat: settings["cloud"]["xai_credential_policy"] == subscription::XAI_PER_CHAT,
            go_listing_available: key.is_some() && go_listing_available(settings),
            configured,
            fallback: fallback(settings, &models),
            policy: RequestPolicy::from_settings(settings),
            binding: binding(settings)?,
            selection: selection(settings)?,
            access,
            authority: models.clone(),
            lmstudio: None,
            stamps: Arc::new(super::selection::stamps(settings)?),
            reported: Arc::default(),
            connections: Arc::default(),
            models,
            client,
        })
    }

    // A failed listing may display previously qualified IDs, but cannot add
    // them to the live model set, renew a receipt or extend its authority.
    fn last_listing(&self, provider: &str) -> Option<Value> {
        let previous = self.connections.get(provider)?;
        if previous["state"] == "unavailable" {
            return previous.get("last_known_listing").cloned();
        }
        if previous["state"] != "ready" {
            return None;
        }
        let checked_at = previous["checked_at"].as_f64()?;
        let reported = self.reported.get(provider)?;
        let group = self
            .models
            .providers
            .as_array()?
            .iter()
            .find(|row| row["id"] == provider && row["discovery"] == "live")?;
        let ids: Vec<_> = group["models"]
            .as_array()?
            .iter()
            .filter(|row| {
                row["selectable"] == true && reported.iter().any(|live| live["id"] == row["id"])
            })
            .filter_map(|row| row["id"].as_str())
            .take(100)
            .collect();
        (!ids.is_empty()).then(|| json!({"checked_at":checked_at,"ids":ids,"selectable":false}))
    }

    pub(super) fn effective(&self, settings: &Value) -> Result<ModelCatalog> {
        if !self.reported.is_empty() {
            ensure!(binding(settings)? == self.binding, "model settings changed");
        }
        ModelCatalog::with_discovered(settings, self.access.as_deref(), &self.reported)
            .map(ModelCatalog::direct_routes)
    }

    pub(super) fn select(
        &self,
        settings: &Value,
        route: Value,
        key: Option<&Path>,
        google: Option<&subscription::google::Source>,
    ) -> Result<Self> {
        if route["mode"] == "cloud" {
            let id = field(&route, "provider");
            if self.reported.contains_key(id)
                && (DesktopProvider::named(id).is_some()
                    || (ChatProfile::builtin_base(id).is_some()
                        || ChatProfile::subscription_base(id).is_some())
                        && settings["cloud"]["provider_options"][id]
                            .get("models")
                            .is_none())
                && self.authority.resolve(&route).is_none()
            {
                ensure!(binding(settings)? == self.binding, "model settings changed");
                let mut next = Self::load(settings, key, google)?;
                next.reported = self.reported.clone();
                next.connections = self.connections.clone();
                next.lmstudio = self.lmstudio.clone();
                next.models = Arc::new(next.effective(settings)?);
                next.fallback = fallback(settings, &next.models);
                next.configured = next.models.default.clone();
                ensure!(
                    next.configured["provider"] == id && next.configured["model"] == route["model"],
                    "invalid default model"
                );
                return Ok(next);
            }
        }
        let configured = if route["mode"] == "cloud" {
            let default = self.effective(settings)?.default;
            ensure!(
                default["provider"] == route["provider"] && default["model"] == route["model"],
                "invalid default model"
            );
            default
        } else {
            route
        };
        Ok(Self {
            configured,
            fallback: fallback(settings, &self.models),
            selection: selection(settings)?,
            ..self.clone()
        })
    }
}

impl Catalog {
    pub(in crate::native) fn model_generation(&self) -> std::sync::Weak<ModelCatalog> {
        Arc::downgrade(&self.snapshot().state.authority)
    }

    pub(in crate::native) fn credential_path(&self) -> Option<&Path> {
        self.key.as_deref()
    }

    pub(in crate::native) fn verify_cloud(&self, settings: &Value) -> Result<()> {
        let state = self.snapshot().state;
        ensure!(
            binding(settings)? == state.binding && selection(settings)? == state.selection,
            "model settings changed"
        );
        Ok(())
    }

    pub(in crate::native) fn inspect_cloud<T>(
        &self,
        read: impl FnOnce(&Value) -> Result<T>,
    ) -> Result<T> {
        let _writer = self.writer.lock().ok().context("settings busy")?;
        document::inspect(&self.dir, |settings| {
            self.verify_cloud(settings)?;
            read(settings)
        })
    }

    pub(in crate::native) fn update_cloud<T>(
        &self,
        edit: impl FnOnce(&mut Value) -> Result<T>,
    ) -> Result<T> {
        self.update_cloud_checked(edit, |_, _| Ok(()))
    }

    pub(in crate::native) fn update_cloud_checked<T>(
        &self,
        edit: impl FnOnce(&mut Value) -> Result<T>,
        check: impl FnOnce(&T, &ModelCatalog) -> Result<()>,
    ) -> Result<T> {
        self.publish_cloud(edit, |_| Ok(()), check)
    }

    fn publish_cloud<T>(
        &self,
        edit: impl FnOnce(&mut Value) -> Result<T>,
        prepare: impl FnOnce(&mut Generation) -> Result<()>,
        check: impl FnOnce(&T, &ModelCatalog) -> Result<()>,
    ) -> Result<T> {
        let _writer = self.writer.lock().ok().context("settings busy")?;
        let (value, next) = document::update(&self.dir, |settings| {
            self.verify_cloud(settings)?;
            let value = edit(settings)?;
            let mut next = Generation::load(settings, self.credential_path(), self.google())?;
            let previous = self.snapshot().state;
            for (id, status) in previous.connections.iter() {
                if next.stamps.contains_key(id) && next.stamps.get(id) == previous.stamps.get(id) {
                    Arc::make_mut(&mut next.connections).insert(id.clone(), status.clone());
                    if id == DesktopProvider::LmStudio.id() {
                        next.lmstudio = previous.lmstudio.clone();
                    }
                    if let Some(rows) = previous.reported.get(id) {
                        Arc::make_mut(&mut next.reported).insert(id.clone(), rows.clone());
                    }
                }
            }
            prepare(&mut next)?;
            if !next.reported.is_empty() {
                next.models = Arc::new(next.effective(settings)?);
                next.fallback = fallback(settings, &next.models);
                if settings["mode"] == "cloud"
                    && DesktopProvider::named(field(&settings["cloud"], "provider")).is_some()
                {
                    next.configured = next.models.default.clone();
                }
            }
            check(&value, &next.models)?;
            Ok((value, Arc::new(next)))
        })?;
        let mut live = self.live.write().unwrap();
        if let Some(access) = &live.access {
            access.retire();
        }
        *live = next;
        Ok(value)
    }
}

pub(in crate::native) struct Probe {
    provider: String,
    pub(in crate::native) lmstudio: Option<DesktopSession>,
    attempt: Arc<()>,
    authority: std::sync::Weak<ModelCatalog>,
}

impl Catalog {
    pub(in crate::native) fn begin_probe(&self, provider: &str) -> Result<Probe> {
        let attempt = Arc::new(());
        let mut active = self
            .checks
            .lock()
            .ok()
            .context("provider checks unavailable")?;
        active.retain(|_, value| value.strong_count() != 0);
        active.insert(provider.to_owned(), Arc::downgrade(&attempt));
        if provider == DesktopProvider::LmStudio.id() {
            if let Some(link) = &self.snapshot().state.lmstudio {
                link.revoke();
            }
        }
        Ok(Probe {
            provider: provider.to_owned(),
            lmstudio: None,
            attempt,
            authority: self.model_generation(),
        })
    }

    pub(in crate::native) fn current_probe(&self, probe: &Probe) -> bool {
        probe.authority.ptr_eq(&self.model_generation())
            && self.checks.lock().is_ok_and(|latest| {
                latest
                    .get(&probe.provider)
                    .is_some_and(|id| id.ptr_eq(&Arc::downgrade(&probe.attempt)))
            })
    }

    fn finish_workspace(
        &self,
        probe: &Probe,
        details: &[Value],
        status: &Value,
        connected: impl Fn() -> bool,
        sessions: &variant1_host::sessions::SessionStore,
    ) -> Result<()> {
        let current = || connected() && self.current_probe(probe);
        let ready = status["state"] == "ready";
        ensure!(ready != details.is_empty(), "invalid workspace check");
        let id = probe.provider.as_str();
        self.publish_cloud(
            |settings| {
                let cloud = &mut settings["cloud"];
                ensure!(
                    current() && subscription::editable(cloud, id),
                    "workspace check expired"
                );
                let row = &mut cloud["oauth"][id];
                ensure!(subscription::owned(id, row), "unverified workspace");
                if id == subscription::CHATGPT {
                    subscription::update_chatgpt_listing(
                        self.credential_path()
                            .context("credential store unavailable")?,
                        row,
                        details,
                    )?;
                } else if id == subscription::google::PROVIDER {
                    self.google()
                        .context("client unavailable")?
                        .update_listing(
                            self.credential_path()
                                .context("credential store unavailable")?,
                            row,
                            details,
                        )?;
                } else if ready {
                    row["workspace_models"] = Value::Array(details.to_vec());
                    row.as_object_mut().unwrap().remove("listing_unavailable");
                    ensure!(subscription::owned(id, row), "invalid workspace listing");
                } else {
                    row["listing_unavailable"] = true.into();
                }
                Ok(())
            },
            |next| {
                Arc::make_mut(&mut next.connections).insert(id.into(), status.clone());
                Arc::make_mut(&mut next.reported).insert(id.into(), details.to_vec());
                Ok(())
            },
            |_, _| {
                ensure!(current(), "workspace check expired");
                sessions.retain_checked_models(id, details)?;
                ensure!(current(), "workspace check expired");
                Ok(())
            },
        )
    }

    pub(in crate::native) fn finish_probe(
        &self,
        probe: Probe,
        details: Vec<Value>,
        status: &Value,
        connected: impl Fn() -> bool,
        sessions: Option<&variant1_host::sessions::SessionStore>,
    ) -> Result<()> {
        if subscription::chat_scoped(&probe.provider) {
            if let Some(store) = sessions {
                return self.finish_workspace(&probe, &details, status, connected, store);
            }
        }
        let _writer = self.writer.lock().ok().context("settings busy")?;
        ensure!(
            connected() && self.current_probe(&probe),
            "provider check expired"
        );
        let next = document::inspect(&self.dir, |settings| {
            self.verify_cloud(settings)?;
            let mut next = self.snapshot().state.as_ref().clone();
            let helper = DesktopProvider::named(&probe.provider);
            let mut report = status.clone();
            if helper.is_none()
                && !subscription::chat_scoped(&probe.provider)
                && sessions.is_none()
                && status["state"] == "unavailable"
            {
                if let Some(listing) = next.last_listing(&probe.provider) {
                    report["last_known_listing"] = listing;
                }
            }
            Arc::make_mut(&mut next.connections).insert(probe.provider.clone(), report);
            let records = Arc::make_mut(&mut next.reported);
            let ready = if helper.is_some() {
                status["state"] == "service_ready"
            } else {
                status["state"] == "ready"
            };
            if helper == Some(DesktopProvider::LmStudio) {
                next.lmstudio = if ready && !details.is_empty() {
                    probe.lmstudio.clone()
                } else {
                    None
                };
            }
            if !details.is_empty() && ready {
                records.insert(probe.provider.clone(), details);
            } else if !subscription::chat_scoped(&probe.provider) {
                records.remove(&probe.provider);
            }
            next.models = Arc::new(next.effective(settings)?);
            if helper.is_some()
                && settings["mode"] == "cloud"
                && settings["cloud"]["provider"] == probe.provider
            {
                next.configured = next.models.default.clone();
            }
            next.fallback = fallback(settings, &next.models);
            Ok(next)
        })?;
        ensure!(
            connected() && self.current_probe(&probe),
            "provider check expired"
        );
        if let Some(store) = sessions {
            if !probe.provider.starts_with("custom-") {
                let retained = next
                    .reported
                    .get(&probe.provider)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                store.retain_checked_models(&probe.provider, retained)?;
            }
        }
        *self.live.write().unwrap() = Arc::new(next);
        Ok(())
    }
}

impl super::Snapshot<'_> {
    pub(in crate::native) fn go_listing_needed(&self) -> bool {
        self.state.go_listing_available
            && !self.provider_profile("opencode-go").is_some_and(|group| {
                group["models"]
                    .as_array()
                    .is_some_and(|models| models.iter().any(|row| row["selectable"] == true))
            })
    }

    pub(in crate::native) fn connection(&self, provider: &str) -> Option<&Value> {
        if provider == DesktopProvider::LmStudio.id()
            && self
                .state
                .lmstudio
                .as_ref()
                .is_some_and(|link| !link.live())
        {
            return None;
        }
        self.state.connections.get(provider).filter(|row| {
            let at = row["checked_at"].as_f64().unwrap_or(0.);
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64();
            (0.0..300.0).contains(&(now - at))
        })
    }
}

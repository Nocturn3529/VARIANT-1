mod attachment;
pub(super) use attachment::Review as AttachmentReview;
mod cloud;
pub(super) mod document;
mod local;
pub(super) use local::PrewarmChoice;
mod selection;
pub(super) use selection::{RoutePin, SwitchTarget};
#[cfg(test)]
mod tests;

use super::field;
use anyhow::{ensure, Context, Result};
use cloud::Generation;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use variant1_host::credentials::subscription::google;
use variant1_host::gateway::CredentialResolver;
use variant1_host::models::{
    foundry, AdmittedRequest, CatalogModel, ChatClient, ChatProfile, DesktopProvider, LocalEngine,
    ModelAccess, ModelCatalog, PromptCount, RequestKind, RequestPlan, RequestPolicy,
};

pub(super) type Rejection = (&'static str, &'static str);
pub(super) const SAVE_FAILED: Rejection = (
    "default_model_save_failed",
    "Could not save the default model. Try again.",
);

pub(super) struct Catalog {
    pub(super) local: LocalEngine,
    pub(super) servers: attachment::Servers,
    local_settings: Arc<Mutex<[u8; 32]>>,
    live: RwLock<Arc<Generation>>,
    checks: Mutex<std::collections::HashMap<String, std::sync::Weak<()>>>,
    key: Option<PathBuf>,
    google: Option<google::Source>,
    services: Option<(PathBuf, CredentialResolver)>,
    action_surface: Value,
    dir: PathBuf,
    writer: Arc<Mutex<()>>,
}

fn build(settings: &Value, access: Option<&ModelAccess>) -> Result<ModelCatalog> {
    match access {
        Some(access) => access.catalog(settings),
        None => ModelCatalog::from_settings(settings),
    }
    .map(ModelCatalog::direct_routes)
}

impl Catalog {
    pub(super) fn chatgpt_host_dir(&self) -> &Path {
        &self.dir
    }

    #[cfg(test)]
    fn open(profile: &Path, key: Option<&Path>) -> Result<Self> {
        Self::open_from(profile, profile, key)
    }

    #[cfg(test)]
    pub(super) fn open_from(profile: &Path, app_root: &Path, key: Option<&Path>) -> Result<Self> {
        Self::open_native(profile, app_root, key, true)
    }

    pub(super) fn google(&self) -> Option<&google::Source> {
        self.google.as_ref().filter(|source| source.current())
    }

    pub(super) fn open_native(
        profile: &Path,
        app_root: &Path,
        key: Option<&Path>,
        profile_only: bool,
    ) -> Result<Self> {
        let google = key.and_then(|_| google::Source::selected(profile_only));
        let dir = profile.canonicalize()?.join("config");
        let mut settings = document::load(&dir)?;
        let live = RwLock::new(Arc::new(Generation::load(&settings, key, google.as_ref())?));
        let local = LocalEngine::new(&settings, app_root, profile)
            .or_else(|_| LocalEngine::unavailable(profile))?;
        Ok(Self {
            local,
            servers: Default::default(),
            checks: Mutex::default(),
            local_settings: Arc::new(Mutex::new(local::digest(&settings)?)),
            live,
            key: key.map(PathBuf::from),
            google,
            services: None,
            writer: Arc::default(),
            action_surface: settings["action_surface"].take(),
            dir,
        })
    }

    pub(super) fn protect_services(&mut self, key: &Path, resolver: CredentialResolver) {
        self.services = Some((key.to_owned(), resolver));
    }

    pub(super) fn snapshot(&self) -> Snapshot<'_> {
        let state = self.live.read().unwrap().clone();
        Snapshot {
            catalog: self,
            listing: state.models.clone(),
            state,
            owner: None,
            reviewed_route: None,
            server: None,
            attachment_required: false,
        }
    }

    pub(super) fn recovery_models(&self) -> Arc<ModelCatalog> {
        self.live.read().unwrap().models.clone()
    }

    pub(super) fn default_route(&self) -> Value {
        self.snapshot().default_route()
    }

    pub(super) fn new_chat_route(&self) -> Value {
        self.snapshot().new_chat().0
    }

    pub(super) fn action_surface(&self) -> &Value {
        &self.action_surface
    }

    pub(super) fn settings_writer(&self) -> Arc<Mutex<()>> {
        self.writer.clone()
    }

    pub(super) fn profile_for(&self, route: &Value) -> Option<ChatProfile> {
        if route["mode"] == "local" {
            return self.local.profile_for(local::requested(route)?);
        }
        self.snapshot().state.models.profile_for(route)
    }

    pub(super) fn desktop_key_ready(&self, settings: &Value) -> bool {
        self.snapshot()
            .state
            .access
            .as_ref()
            .is_some_and(|access| access.desktop_key_ready(settings))
    }

    pub(super) fn desktop_check(
        &self,
        settings: &Value,
        revision: u64,
    ) -> Result<variant1_host::models::Discovery> {
        Ok(self
            .snapshot()
            .state
            .access
            .as_ref()
            .context("account unavailable")?
            .desktop_discovery(settings, revision)?)
    }

    pub(super) fn subscription_check(
        &self,
        settings: &Value,
        id: &str,
    ) -> Result<variant1_host::models::Discovery> {
        Ok(self
            .snapshot()
            .state
            .access
            .as_ref()
            .context("account unavailable")?
            .subscription_discovery(settings, id)?)
    }

    pub(super) fn client(&self) -> Result<ChatClient> {
        Ok(self
            .live
            .read()
            .ok()
            .context("catalog unavailable")?
            .client
            .clone())
    }

    #[cfg(test)]
    async fn request_profile(&self, route: &Value, chat_id: &str) -> Result<ChatProfile> {
        self.snapshot().request_profile(route, chat_id).await
    }

    #[cfg(test)]
    fn providers_for(&self, route: &Value) -> Value {
        self.snapshot().providers_for(route, None)
    }

    pub(super) fn normalized_route(&self, route: &Value) -> Option<Value> {
        if route["mode"] == "local" {
            let mut target = self.local.projection_route(local::requested(route)?)?;
            target.as_object_mut()?.remove("wire_identity");
            return Some(target);
        }
        let view = self.snapshot();
        let normalized = view.state.models.normalized_route(route)?;
        (!view.state.chat_scoped(field(&normalized, "provider"))).then_some(normalized)
    }

    fn choice(&self, msg: &Value) -> Result<Value, Rejection> {
        if msg.get("request_id").is_some_and(|id| !id.is_string())
            || field(msg, "request_id").chars().count() > 512
        {
            return Err(("invalid_request_id", "Choose a valid request ID."));
        }
        if msg.get("scope").is_some_and(|v| !v.is_string())
            || !matches!(
                field(msg, "scope").to_ascii_lowercase().as_str(),
                "" | "default" | "global"
            )
            || [
                "id",
                "session_id",
                "chat_id",
                "account_id",
                "credential_id",
                "reasoning_effort",
                "reasoning_enabled",
            ]
            .iter()
            .any(|key| msg.get(key).is_some())
        {
            return Err((
                "invalid_scope",
                "Choose a chat or the default model for new chats.",
            ));
        }
        let mode = field(msg, "mode");
        if !mode.eq_ignore_ascii_case("cloud") && !mode.eq_ignore_ascii_case("local") {
            return Err(("invalid_mode", "mode must be 'local' or 'cloud'"));
        }
        let raw = field(msg, "provider");
        if msg.get("provider").is_some_and(|v| !v.is_string()) {
            return Err(("invalid_provider", "Choose a valid provider."));
        }
        if mode.eq_ignore_ascii_case("local") {
            if !matches!(raw, "" | "local") || msg.get("model").is_some_and(|v| v != "") {
                return Err((
                    "invalid_local_selection",
                    "Use the local model picker to load a model.",
                ));
            }
            let route = local::default(&self.local);
            if let Some(expected) = msg.get("expected_local_model") {
                if !route.as_ref().is_some_and(|r| r["model"] == *expected) {
                    return Err((
                        "local_model_changed",
                        "The local model changed. Refresh the model list and choose again.",
                    ));
                }
            }
            return route.ok_or((
                "model_unavailable",
                "Load a local model before choosing it.",
            ));
        }
        if msg.get("expected_local_model").is_some() {
            return Err(("invalid_scope", "Choose a local model for this default."));
        }
        if raw.is_empty() || raw.chars().count() > 80 || raw.chars().any(char::is_control) {
            return Err(("invalid_provider", "Choose a valid provider."));
        }
        let model = msg["model"].as_str().unwrap_or_default();
        if model.trim().is_empty()
            || model.chars().count() > 300
            || model
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() && c != ' ')
        {
            return Err(("invalid_model", "Choose a valid cloud model."));
        }
        let builtin = ChatProfile::builtin_providers()
            .chain(ChatProfile::subscription_providers())
            .chain(DesktopProvider::all().map(DesktopProvider::id))
            .chain([foundry::ID])
            .find(|p| p.eq_ignore_ascii_case(raw));
        let provider = builtin.unwrap_or(raw);
        if self.snapshot().provider_profile(provider).is_none() {
            if builtin.is_some() {
                return Err((
                    "provider_not_configured",
                    "Connect this provider before choosing its model.",
                ));
            }
            return Err((
                "unknown_provider",
                "This provider is unavailable. Choose another provider.",
            ));
        }
        let route = json!({"mode":"cloud","provider":provider,"model":model.trim()});
        if self.normalized_route(&route).is_none() {
            return Err((
                "unsupported_model_route",
                "Choose a model available from this provider.",
            ));
        }
        Ok(route)
    }

    pub(super) fn save_default(&self, msg: &Value) -> Result<Value, Rejection> {
        let _writer = self.writer.lock().map_err(|_| SAVE_FAILED)?;
        let route = self.choice(msg)?;
        let previous = self.snapshot();
        let next = document::update(&self.dir, |settings| {
            let selected = self.select(settings, &route, &previous.state)?;
            previous
                .state
                .select(settings, selected, self.credential_path(), self.google())
        })
        .map_err(|_| SAVE_FAILED)?;
        if !Arc::ptr_eq(&next.authority, &previous.state.authority) {
            if let Some(access) = &previous.state.access {
                access.retire();
            }
        }
        *self.live.write().unwrap() = Arc::new(next);
        Ok(route)
    }

    fn select(&self, settings: &mut Value, route: &Value, state: &Generation) -> Result<Value> {
        if route["mode"] == "local" {
            ensure!(
                self.local.status()["switching"] == false
                    && local::digest(settings)? == *self.local_settings.lock().unwrap()
                    && local::default(&self.local).as_ref() == Some(route),
                "local model changed"
            );
            settings["mode"] = "local".into();
            return Ok(route.clone());
        }
        ensure!(settings["cloud"].is_object(), "invalid cloud settings");
        let provider = field(route, "provider");
        ensure!(
            !state.chat_scoped(provider),
            "Choose this workspace model for an individual chat."
        );
        let effective = state.effective(settings)?;
        let before = self.profile_for(route).context("unavailable route")?;
        let active = effective.profile_for(route).context("route changed")?;
        ensure!(
            before.wire_identity(provider, "") == active.wire_identity(provider, "")
                && before.needs_credential() == active.needs_credential()
                && self.normalized_route(route) == effective.normalized_route(route),
            "route changed"
        );
        settings["mode"] = "cloud".into();
        let cloud = &mut settings["cloud"];
        let previous = field(cloud, "provider").to_owned();
        if previous != provider
            && ChatProfile::builtin_providers()
                .chain(ChatProfile::subscription_providers())
                .chain(DesktopProvider::all().map(DesktopProvider::id))
                .any(|id| id == previous)
            && cloud["provider_options"][&previous].get("models").is_none()
            && field(cloud, &format!("{previous}_model")).is_empty()
            && effective
                .resolve(&json!({"mode":"cloud","provider":previous,"model":cloud["model"]}))
                .is_some()
        {
            cloud[format!("{previous}_model")] = cloud["model"].clone();
        }
        cloud["provider"] = route["provider"].clone();
        cloud[format!("{provider}_model")] = route["model"].clone();
        Ok(route.clone())
    }
}

pub(super) struct Snapshot<'a> {
    catalog: &'a Catalog,
    state: Arc<Generation>,
    listing: Arc<ModelCatalog>,
    owner: Option<String>,
    reviewed_route: Option<Value>,
    server: Option<Arc<attachment::Server>>,
    attachment_required: bool,
}

impl Snapshot<'_> {
    pub(super) fn default_route(&self) -> Value {
        if self
            .state
            .chat_scoped(field(&self.state.configured, "provider"))
        {
            return Value::Null;
        }
        if self.state.configured["mode"] == "local" {
            local::default(&self.catalog.local).unwrap_or(Value::Null)
        } else {
            self.state.configured.clone()
        }
    }

    pub(super) fn new_chat(&self) -> (Value, &'static str) {
        let default = self.default_route();
        if default.is_null() && self.state.configured["mode"] == "local" {
            if let Some(route) = self.state.new_chat_fallback(self.catalog) {
                return (route, "fallback");
            }
        }
        (default, "configured")
    }

    pub(super) async fn request_profile(
        &self,
        route: &Value,
        chat_id: &str,
    ) -> Result<ChatProfile> {
        ensure!(
            route["mode"] != "local",
            "local request requires an engine lease"
        );
        ensure!(
            self.owner.as_ref().is_none_or(|id| id == chat_id)
                && (!self.state.chat_scoped(field(route, "provider"))
                    || self.reviewed_route.as_ref() == Some(route)
                        && self.owner.as_deref() == Some(chat_id))
                && Arc::ptr_eq(&self.catalog.snapshot().listing, &self.listing),
            "model settings changed"
        );
        let profile = self
            .state
            .models
            .profile_for(route)
            .context("unavailable route")?;
        let access = self.state.access.clone();
        let lmstudio = self.state.lmstudio.clone();
        let models = self.catalog.key.clone();
        let services = self.catalog.services.clone();
        let google = self.catalog.google.clone();
        let dir = self.catalog.dir.clone();
        let writer = self.catalog.settings_writer();
        let route = route.clone();
        let chat = chat_id.to_owned();
        let profile = tokio::task::spawn_blocking(move || {
            let _guard = writer
                .lock()
                .map_err(|_| anyhow::anyhow!("settings busy"))?;
            document::inspect(&dir, |settings| {
                if let Some(helper) = DesktopProvider::named(field(&route, "provider")) {
                    ensure!(
                        helper.enabled(&settings["cloud"]) && profile.base_url() == helper.base(),
                        "desktop helper changed"
                    );
                }
                let profile = if profile.needs_credential() {
                    access
                        .context("missing credentials")?
                        .authenticate(settings, &route, profile, &chat)?
                } else {
                    profile
                };
                let profile = match lmstudio {
                    Some(link) if field(&route, "provider") == DesktopProvider::LmStudio.id() => {
                        link.authorize(profile)?
                    }
                    _ => profile,
                };
                Ok(profile.with_source_checks(
                    settings,
                    models.as_deref(),
                    services.as_ref().map(|(key, _)| key.as_path()),
                    services.as_ref().map(|(_, resolve)| resolve),
                    google.as_ref(),
                )?)
            })
        })
        .await??;
        ensure!(
            Arc::ptr_eq(&self.catalog.snapshot().listing, &self.listing),
            "model settings changed"
        );
        Ok(profile)
    }

    pub(super) fn resolve(&self, route: &Value) -> Option<&CatalogModel> {
        self.state.models.resolve(route)
    }

    pub(super) fn local_status(&self, route: &Value) -> Option<Value> {
        if route["mode"] != "local" {
            return None;
        }
        if self.attachment_required {
            return self
                .server
                .as_ref()
                .filter(|s| s.matches(route))
                .map(|s| s.status());
        }
        let selected = self.catalog.normalized_route(route)?;
        let mut status = self.catalog.local.status();
        if selected["model"] != status["model"] {
            return None;
        }
        if status["ready"] != true && status["effective_context_source"] != "configured" {
            status["effective_context"] = Value::Null;
        }
        Some(status)
    }

    pub(super) fn preflight(
        &self,
        kind: RequestKind,
        route: &Value,
        history: &[Value],
        exact: Option<u64>,
    ) -> Result<AdmittedRequest> {
        Ok(self
            .request_plan(kind, route, history)?
            .admit(exact.map(PromptCount::Exact))?)
    }

    pub(super) fn request_plan(
        &self,
        kind: RequestKind,
        route: &Value,
        history: &[Value],
    ) -> Result<RequestPlan> {
        let local = route["mode"] == "local";
        let (limit, conservative) = if local {
            let status = self
                .local_status(route)
                .filter(|status| status["ready"] == true)
                .context("local model unavailable")?;
            (
                status["effective_context"].as_u64(),
                status["effective_context_source"] == "conservative_fit_floor",
            )
        } else {
            (
                self.resolve(route).context("route unavailable")?.limit,
                false,
            )
        };
        let mut plan = self.state.policy.plan(kind, local, limit, history);
        plan.fallback_context |= conservative;
        Ok(plan)
    }

    pub(super) fn provider_profile(&self, id: &str) -> Option<&Value> {
        if id == google::PROVIDER {
            self.catalog.google()?;
        }
        self.state
            .models
            .providers
            .as_array()?
            .iter()
            .find(|row| row["id"] == id)
    }

    pub(super) fn providers_for(&self, route: &Value, owner: Option<&str>) -> Value {
        let mut providers = self.state.models.providers_for(route);
        if let Some(rows) = providers.as_array_mut() {
            rows.retain_mut(|group| {
                let provider = field(group, "id");
                if !self.state.chat_scoped(provider) {
                    return true;
                }
                let Some(binding) = owner.and_then(|chat| self.binding(chat, provider)) else {
                    return false;
                };
                group["account_binding"] = binding.into();
                true
            });
        }
        if let (Some(rows), Some(local)) = (
            providers.as_array_mut(),
            self.catalog.local.provider(field(route, "model")),
        ) {
            if route["mode"] == "local" {
                rows.insert(0, local)
            } else {
                rows.push(local)
            }
        }
        providers
    }
}

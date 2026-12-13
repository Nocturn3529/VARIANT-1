pub(super) mod document;
mod local;
#[cfg(test)]
mod tests;

use super::field;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use variant1_host::models::{
    CatalogModel, ChatClient, ChatProfile, LocalEngine, ModelAccess, ModelCatalog,
};

pub(super) type Rejection = (&'static str, &'static str);
pub(super) const SAVE_FAILED: Rejection = (
    "default_model_save_failed",
    "Could not save the default model. Try again.",
);

pub(super) struct Catalog {
    pub(super) local: LocalEngine,
    local_settings: Arc<Mutex<[u8; 32]>>,
    models: ModelCatalog,
    action_surface: Value,
    dir: PathBuf,
    current: RwLock<Value>,
    writer: Arc<Mutex<()>>,
    access: Option<Arc<ModelAccess>>,
}

fn build(settings: &Value, access: Option<&ModelAccess>) -> Result<ModelCatalog> {
    match access {
        Some(access) => access.catalog(settings),
        None => ModelCatalog::from_settings(settings),
    }
}

impl Catalog {
    pub(super) fn load_from(profile: &Path, app_root: &Path) -> Result<Self> {
        let key = std::env::var_os("VARIANT1_RUST_MODEL_CREDENTIALS").map(PathBuf::from);
        Self::open_from(profile, app_root, key.as_deref())
    }

    #[cfg(test)]
    fn open(profile: &Path, key: Option<&Path>) -> Result<Self> {
        Self::open_from(profile, profile, key)
    }

    fn open_from(profile: &Path, app_root: &Path, key: Option<&Path>) -> Result<Self> {
        let dir = profile.canonicalize()?.join("config");
        let mut settings = document::load(&dir)?;
        let access = key
            .map(|key| ModelAccess::open(&settings, key))
            .transpose()?
            .map(Arc::new);
        let models = build(&settings, access.as_deref())?;
        let local = LocalEngine::new(&settings, app_root, profile)
            .or_else(|_| LocalEngine::unavailable(profile))?;
        let default = if settings["mode"] == "local" || settings.get("mode").is_none() {
            json!({"mode":"local"})
        } else {
            models.default.clone()
        };
        Ok(Self {
            local,
            local_settings: Arc::new(Mutex::new(local::digest(&settings)?)),
            current: RwLock::new(default),
            writer: Arc::default(),
            action_surface: settings["action_surface"].take(),
            models,
            access,
            dir,
        })
    }

    pub(super) fn default_route(&self) -> Value {
        let route = self.current.read().unwrap().clone();
        if route["mode"] == "local" {
            local::default(&self.local).unwrap_or(Value::Null)
        } else {
            route
        }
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
        self.models.profile_for(route)
    }

    pub(super) fn client(&self) -> Result<ChatClient> {
        Ok(match &self.access {
            Some(access) => access.client()?,
            None => ChatClient::loopback()?,
        })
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
        let profile = self.profile_for(route).context("unavailable route")?;
        if !profile.needs_credential() {
            return Ok(profile);
        }
        let access = self.access.clone().context("missing credentials")?;
        let dir = self.dir.clone();
        let writer = self.settings_writer();
        let route = route.clone();
        let chat = chat_id.to_owned();
        tokio::task::spawn_blocking(move || {
            let _guard = writer
                .lock()
                .map_err(|_| anyhow::anyhow!("settings busy"))?;
            document::inspect(&dir, |settings| {
                Ok(access.authenticate(settings, &route, profile, &chat)?)
            })
        })
        .await?
    }

    pub(super) fn resolve(&self, route: &Value) -> Option<&CatalogModel> {
        self.models.resolve(route)
    }

    pub(super) fn provider_profile(&self, id: &str) -> Option<&Value> {
        self.models
            .providers
            .as_array()?
            .iter()
            .find(|row| row["id"] == id)
    }

    pub(super) fn providers_for(&self, route: &Value) -> Value {
        let mut providers = self.models.providers_for(route);
        if let (Some(rows), Some(local)) = (
            providers.as_array_mut(),
            self.local.provider(field(route, "model")),
        ) {
            if route["mode"] == "local" {
                rows.insert(0, local)
            } else {
                rows.push(local)
            }
        }
        providers
    }

    pub(super) fn normalized_route(&self, route: &Value) -> Option<Value> {
        if route["mode"] == "local" {
            let mut target = self.local.projection_route(local::requested(route)?)?;
            target.as_object_mut()?.remove("wire_identity");
            return Some(target);
        }
        self.models.normalized_route(route)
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
            return local::default(&self.local).ok_or((
                "model_unavailable",
                "Load a local model before choosing it.",
            ));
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
        let builtin = ChatProfile::builtin_providers().find(|p| p.eq_ignore_ascii_case(raw));
        let provider = builtin.unwrap_or(raw);
        if !self
            .models
            .providers
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["id"] == provider))
        {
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
        let route = self.choice(msg)?;
        let _writer = self.writer.lock().map_err(|_| SAVE_FAILED)?;
        let next = document::update(&self.dir, |settings| self.select(settings, &route))
            .map_err(|_| SAVE_FAILED)?;
        *self.current.write().unwrap() = next;
        Ok(route)
    }

    fn select(&self, settings: &mut Value, route: &Value) -> Result<Value> {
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
        let effective = build(settings, self.access.as_deref())?;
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
            && ChatProfile::builtin_providers().any(|id| id == previous)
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
        let next = build(settings, self.access.as_deref())?.default;
        ensure!(
            next["provider"] == provider && next["model"] == route["model"],
            "invalid default model"
        );
        Ok(next)
    }
}

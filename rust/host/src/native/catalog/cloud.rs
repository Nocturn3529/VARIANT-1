use super::{
    build, document, field, Catalog, ChatClient, ChatProfile, ModelAccess, ModelCatalog,
    RequestPolicy,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::Arc;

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

fn fallback(settings: &Value, models: &ModelCatalog) -> Option<Value> {
    let cloud = &settings["cloud"];
    let selected = field(cloud, "provider");
    let mut registered = ChatProfile::builtin_providers().collect::<Vec<_>>();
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
            let id =
                ChatProfile::builtin_providers().find(|id| id.eq_ignore_ascii_case(name.trim()))?;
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
    pub(super) client: ChatClient,
    pub(super) configured: Value,
    pub(super) fallback: Option<Value>,
    pub(super) policy: RequestPolicy,
    binding: [u8; 32],
    selection: [u8; 32],
}

impl Generation {
    pub(super) fn load(settings: &Value, key: Option<&Path>) -> Result<Self> {
        let access = key
            .map(|p| ModelAccess::open(settings, p))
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
            configured,
            fallback: fallback(settings, &models),
            policy: RequestPolicy::from_settings(settings),
            binding: binding(settings)?,
            selection: selection(settings)?,
            access,
            models,
            client,
        })
    }

    pub(super) fn select(&self, settings: &Value, route: Value) -> Result<Self> {
        Ok(Self {
            configured: route,
            fallback: fallback(settings, &self.models),
            selection: selection(settings)?,
            ..self.clone()
        })
    }
}

impl Catalog {
    pub(in crate::native) fn model_generation(&self) -> std::sync::Weak<ModelCatalog> {
        Arc::downgrade(&self.snapshot().state.models)
    }

    pub(in crate::native) fn credential_path(&self) -> Option<&Path> {
        self.key.as_deref()
    }

    fn verify_cloud(&self, settings: &Value) -> Result<()> {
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
        let _writer = self.writer.lock().ok().context("settings busy")?;
        let (value, next) = document::update(&self.dir, |settings| {
            self.verify_cloud(settings)?;
            let value = edit(settings)?;
            let next = Generation::load(settings, self.credential_path())?;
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

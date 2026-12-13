use super::{document, field, Catalog};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use variant1_host::models::LocalEngine;

pub(super) fn digest(settings: &Value) -> Result<[u8; 32]> {
    let mut hash = Sha256::new();
    for value in [
        &settings["local"],
        &settings["inference"]["runtime"],
        &settings["action_surface"]["support_matrix"],
        &settings["astb"]["support_matrix"],
    ] {
        hash.update(serde_json::to_vec(value)?);
        hash.update([0]);
    }
    Ok(hash.finalize().into())
}

pub(super) fn default(local: &LocalEngine) -> Option<Value> {
    let model = local.default_model();
    (!model.is_empty()).then(|| json!({"mode":"local","provider":"local","model":model}))
}

pub(super) fn requested(route: &Value) -> Option<&str> {
    if route
        .get("provider")
        .is_some_and(|p| p != "local" && p != "")
        || [
            "account_id",
            "credential_id",
            "reasoning_effort",
            "reasoning_enabled",
        ]
        .iter()
        .any(|key| route.get(key).is_some_and(|v| v != ""))
    {
        return None;
    }
    route["model"]
        .as_str()
        .filter(|s| !s.is_empty() && s.trim() == *s)
}

impl Catalog {
    pub(in crate::native) fn projection_route(&self, route: &Value) -> Option<Value> {
        if route["mode"] == "local" {
            return self.local.projection_route(requested(route)?);
        }
        Some(
            self.profile_for(route)?
                .projection_route(field(route, "provider"), ""),
        )
    }

    pub(in crate::native) fn local_target(&self, path: &str) -> Option<Value> {
        self.local.target(path)
    }

    pub(in crate::native) fn requested_local(&self, msg: &Value) -> Option<Value> {
        if msg["mode"] != "local" {
            return None;
        }
        let target = self.local_target(requested(msg)?)?;
        if msg
            .get("mmproj")
            .is_some_and(|v| v != "" && *v != target["mmproj"])
        {
            return None;
        }
        Some(target)
    }

    pub(in crate::native) async fn select_local(&self, path: &str, mmproj: &str) -> Result<()> {
        let dir = self.dir.clone();
        let writer = self.settings_writer();
        let pin = self.local_settings.clone();
        let (dir, writer, pin) = tokio::task::spawn_blocking(move || {
            {
                let _writer = writer
                    .lock()
                    .map_err(|_| anyhow::anyhow!("settings busy"))?;
                let current = pin
                    .lock()
                    .map_err(|_| anyhow::anyhow!("local settings unavailable"))?;
                document::inspect(&dir, |settings| {
                    ensure!(*current == digest(settings)?, "local configuration changed");
                    Ok(())
                })?;
            }
            Ok::<_, anyhow::Error>((dir, writer, pin))
        })
        .await??;
        self.local
            .select(path, mmproj, move |model, projector| {
                let _writer = writer
                    .lock()
                    .map_err(|_| anyhow::anyhow!("settings busy"))?;
                let mut current = pin
                    .lock()
                    .map_err(|_| anyhow::anyhow!("local settings unavailable"))?;
                *current = document::update(&dir, |settings| {
                    ensure!(*current == digest(settings)?, "local configuration changed");
                    if settings.get("local").is_none() {
                        settings["local"] = json!({})
                    }
                    let local = settings["local"]
                        .as_object_mut()
                        .context("invalid local settings")?;
                    local.insert("model".into(), model.into());
                    local.insert("mmproj".into(), projector.into());
                    digest(settings)
                })?;
                Ok(())
            })
            .await
    }
}

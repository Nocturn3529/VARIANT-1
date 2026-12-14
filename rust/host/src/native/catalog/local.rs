use super::{document, field, Catalog};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Weak;
use variant1_host::models::{LocalEngine, LocalPrewarm, ModelCatalog};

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
    let runtime = field(&settings["inference"], "runtime");
    if super::attachment::supported(runtime) {
        hash.update(serde_json::to_vec(
            &settings["inference"]["runtimes"][runtime],
        )?);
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

pub(in crate::native) struct PrewarmChoice {
    local: LocalPrewarm,
    binding: [u8; 32],
    models: Weak<ModelCatalog>,
    pub(in crate::native) enabled: bool,
    eligible: bool,
}

impl PrewarmChoice {
    pub(in crate::native) fn paths(&self) -> Option<(&str, &str, &str)> {
        self.local.paths().filter(|_| self.eligible)
    }
}

fn managed_paths(local: &Value) -> Result<(&str, &str)> {
    let binary = field(local, "binary");
    let model = field(local, "model");
    ensure!(
        local["autostart"] == true
            && local.get("enabled").is_none_or(|v| v == true)
            && local["binary"] == binary
            && local["model"] == model
            && (std::path::Path::new(binary).is_absolute()
                || matches!(binary, "bin/llama-server" | "bin/llama-server.exe"))
            && std::path::Path::new(model).is_absolute()
            && local.get("mmproj").is_none_or(Value::is_string),
        "background startup unavailable"
    );
    Ok((model, field(local, "mmproj")))
}

impl Catalog {
    pub(in crate::native) fn review_prewarm(&self) -> Result<PrewarmChoice> {
        let _writer = self.writer.lock().ok().context("settings busy")?;
        let settings = document::load(&self.dir)?;
        self.verify_cloud(&settings)?;
        let binding = digest(&settings)?;
        ensure!(
            binding == *self.local_settings.lock().unwrap(),
            "local settings changed"
        );
        let config = &settings["local"];
        ensure!(
            config.get("prewarm").is_none_or(Value::is_boolean),
            "invalid prewarm setting"
        );
        let local = self.local.prewarm_target()?;
        let eligible = local.paths().is_some_and(|(model, projector, _)| {
            managed_paths(config).is_ok_and(|saved| saved == (model, projector))
        });
        Ok(PrewarmChoice {
            local,
            binding,
            models: self.model_generation(),
            enabled: config["prewarm"] == true,
            eligible,
        })
    }

    pub(in crate::native) fn confirm_prewarm(
        &self,
        reviewed: &PrewarmChoice,
        check: impl Fn() -> Result<()>,
    ) -> Result<()> {
        let _writer = self.writer.lock().ok().context("settings busy")?;
        let mut current = self
            .local_settings
            .lock()
            .ok()
            .context("local settings unavailable")?;
        ensure!(
            *current == reviewed.binding
                && reviewed.models.ptr_eq(&self.model_generation())
                && (reviewed.enabled || reviewed.eligible)
                && self.local.prewarm_target()? == reviewed.local,
            "selection changed"
        );
        let enabled = !reviewed.enabled;
        *current = document::update_then(
            &self.dir,
            |settings| {
                check()?;
                self.verify_cloud(settings)?;
                ensure!(digest(settings)? == reviewed.binding, "settings changed");
                settings["local"]["prewarm"] = enabled.into();
                digest(settings)
            },
            || {
                check()?;
                self.local
                    .publish_reviewed_prewarm(&reviewed.local, enabled)
            },
        )?;
        Ok(())
    }

    pub(in crate::native) fn inspect_runtime<T>(
        &self,
        read: impl FnOnce(&Value) -> Result<T>,
    ) -> Result<T> {
        self.inspect_cloud(|settings| {
            let current = self
                .local_settings
                .lock()
                .ok()
                .context("local settings unavailable")?;
            ensure!(*current == digest(settings)?, "local configuration changed");
            read(settings)
        })
    }

    pub(in crate::native) fn save_prewarm(&self, enabled: bool) -> Result<Option<u64>> {
        let _writer = self.writer.lock().ok().context("settings busy")?;
        let mut current = self
            .local_settings
            .lock()
            .ok()
            .context("local settings unavailable")?;
        *current = document::update(&self.dir, |settings| {
            ensure!(*current == digest(settings)?, "local configuration changed");
            if settings.get("local").is_none() {
                settings["local"] = json!({});
            }
            let local = settings["local"]
                .as_object_mut()
                .context("invalid local settings")?;
            ensure!(
                local.get("prewarm").is_none_or(Value::is_boolean),
                "invalid prewarm setting"
            );
            local.insert("prewarm".into(), enabled.into());
            digest(settings)
        })?;
        Ok(self.local.publish_prewarm(enabled))
    }

    pub(in crate::native) fn prewarm_policy(&self) -> Result<(bool, String, String)> {
        self.inspect_runtime(|settings| {
            let local = &settings["local"];
            let enabled = local["prewarm"]
                .as_bool()
                .context("invalid prewarm setting")?;
            ensure!(enabled == self.local.prewarm(), "prewarm changed");
            let cloud = settings["mode"] == "cloud";
            if !enabled {
                return Ok((cloud, String::new(), String::new()));
            }
            let (model, projector) = managed_paths(local)?;
            Ok((cloud, model.to_owned(), projector.to_owned()))
        })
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

    pub(in crate::native) async fn local_writer(
        &self,
    ) -> Result<impl FnOnce(&str, &str) -> Result<()> + Send + 'static> {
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
        Ok(move |model: &str, projector: &str| {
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
    }

    pub(in crate::native) async fn select_local(&self, path: &str, mmproj: &str) -> Result<()> {
        self.local
            .select(path, mmproj, self.local_writer().await?)
            .await
    }

    pub(in crate::native) async fn delete_local(&self, id: String) -> Result<Value> {
        let writer = self.local_writer().await?;
        self.local.delete_download(id, move || writer("", "")).await
    }
}

impl Catalog {
    pub(in crate::native) fn install_binding(&self) -> Result<String> {
        self.inspect_runtime(|settings| Ok(format!("{:x}", Sha256::digest(digest(settings)?))))
    }

    pub(in crate::native) fn save_install(&self, binding: &str, installed: &Value) -> Result<()> {
        let _writer = self.writer.lock().ok().context("settings busy")?;
        let mut current = self
            .local_settings
            .lock()
            .ok()
            .context("local settings unavailable")?;
        *current = document::update(&self.dir, |settings| {
            ensure!(
                *current == digest(settings)?
                    && format!("{:x}", Sha256::digest(*current)) == binding,
                "local settings changed"
            );
            if settings.get("local").is_none() {
                settings["local"] = json!({});
            }
            let local = settings["local"]
                .as_object_mut()
                .context("invalid local settings")?;
            for (src, dst) in [
                ("binary", "binary"),
                ("backend", "backend"),
                ("tag", "runtime_tag"),
            ] {
                let value = installed[src]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .context("invalid runtime receipt")?;
                local.insert(dst.into(), json!(value));
            }
            digest(settings)
        })?;
        Ok(())
    }
}

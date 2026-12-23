use super::{egress, ChatProfile, Endpoint, ResponseError};
use crate::credentials::CredentialStore;
use crate::gateway::CredentialResolver;
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;
use zeroize::Zeroizing;

const BLOCKED: ResponseError = ResponseError::SecretEgress;

#[derive(Default)]
pub(super) struct Guard {
    values: Zeroizing<Vec<(String, String)>>,
    bytes: usize,
}

impl Guard {
    fn push(&mut self, label: &str, value: &str) -> Result<(), ResponseError> {
        if value.chars().take(4).count() < 4 {
            return Ok(());
        }
        self.bytes = self.bytes.checked_add(value.len()).ok_or(BLOCKED)?;
        if self.bytes > (4 << 20) || self.values.len() >= 4096 {
            return Err(BLOCKED);
        }
        self.values.push((label.to_owned(), value.to_owned()));
        Ok(())
    }

    fn collect(
        &mut self,
        cloud: &Value,
        selected: Option<&Path>,
        services: bool,
    ) -> Result<(), ResponseError> {
        let mut store = None;
        let mut include = |id: &str, field: &str, raw: &Value| -> Result<(), ResponseError> {
            if id.starts_with("service-") != services || raw.is_null() || raw == "" {
                return Ok(());
            }
            let text = raw.as_str().ok_or(BLOCKED)?;
            let label = if services { "service" } else { field };
            if !text.starts_with("fernet:") && !text.starts_with("dpapi:") {
                return self.push(label, text.strip_prefix("plain:").unwrap_or(text));
            }
            let Some(key) = selected else { return Ok(()) };
            if store.is_none() {
                if !key.is_absolute() || !key.symlink_metadata().is_ok_and(|item| item.is_file()) {
                    return Err(BLOCKED);
                }
                store = Some(CredentialStore::open(key).map_err(|_| BLOCKED)?);
            }
            let bytes = store
                .as_ref()
                .ok_or(BLOCKED)?
                .unseal(text)
                .map_err(|_| BLOCKED)?;
            self.push(label, std::str::from_utf8(&bytes).map_err(|_| BLOCKED)?)
        };
        for (id, raw) in cloud["keys"].as_object().into_iter().flatten() {
            include(id, "provider", raw)?;
        }
        for (id, rows) in cloud["credential_pools"].as_object().into_iter().flatten() {
            for row in rows.as_array().into_iter().flatten() {
                include(id, "provider", &row["secret"])?;
            }
        }
        for (id, row) in cloud["oauth"].as_object().into_iter().flatten() {
            if row["managed_external"] == true || row["auth_flow"] == "codex_cli" {
                continue;
            }
            if id == crate::credentials::subscription::google::PROVIDER {
                include(id, "oauth", &row["google_project"])?;
            }
            for field in ["access_token", "refresh_token", "client_secret"] {
                include(id, "oauth", &row[field])?;
            }
        }
        Ok(())
    }

    pub(super) fn apply(&self, payload: &mut Value) -> Result<(), ResponseError> {
        egress::protect(payload, &self.values)
    }
}

impl ChatProfile {
    pub fn with_cloud_checks(
        self,
        settings: &Value,
        models: Option<&Path>,
        services: Option<&Path>,
        messaging: Option<&CredentialResolver>,
    ) -> Result<Self, ResponseError> {
        self.with_source_checks(settings, models, services, messaging, None)
    }

    pub fn with_source_checks(
        mut self,
        settings: &Value,
        models: Option<&Path>,
        services: Option<&Path>,
        messaging: Option<&CredentialResolver>,
        google: Option<&crate::credentials::subscription::google::Source>,
    ) -> Result<Self, ResponseError> {
        if self.endpoint() == Endpoint::Local || self.egress.is_some() {
            return Err(ResponseError::Configuration);
        }
        let mut guard = Guard::default();
        if let Some(google) = google {
            guard.push("oauth", google.guard_secret())?;
        }
        guard.collect(&settings["cloud"], models, false)?;
        guard.collect(&settings["cloud"], services, true)?;
        if let Some(resolve) = messaging {
            for adapter in ["discord", "telegram"] {
                if let Some(value) = resolve(adapter).map_err(|_| BLOCKED)? {
                    guard.push("messaging", &value)?;
                }
            }
        }
        self.egress = Some(Arc::new(guard));
        Ok(self)
    }
}

#[cfg(test)]
mod tests;

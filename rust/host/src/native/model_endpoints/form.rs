use super::{field, Problem, BAD_FORM, NEW_ENDPOINT};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashSet;
use variant1_host::models::ChatProfile;
use zeroize::Zeroizing;

pub(super) fn id(value: &str) -> bool {
    value.starts_with("custom-")
        && (8..=80).contains(&value.len())
        && value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"-_.".contains(&c))
}

fn slug(name: &str) -> String {
    let normalized = name.to_lowercase();
    let parts: Vec<_> = normalized
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|p| !p.is_empty())
        .collect();
    let joined = parts.join("-");
    let raw = joined.strip_prefix("custom-").unwrap_or(&joined);
    let stem = if raw.is_empty() { "endpoint" } else { raw };
    format!(
        "custom-{}",
        stem[..stem.len().min(72)].trim_end_matches('-')
    )
}

fn text<'a>(value: &'a Value, limit: usize, secret: &str) -> Result<&'a str> {
    let value = value.as_str().context(Problem(BAD_FORM))?.trim();
    ensure!(
        value.chars().count() <= limit
            && !value.chars().any(char::is_control)
            && (secret.is_empty() || !value.contains(secret)),
        Problem(BAD_FORM)
    );
    Ok(value)
}

pub(super) fn context(value: &Value) -> Result<u64> {
    if value.is_null() || value == "" {
        return Ok(0);
    }
    let count = value
        .as_u64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .context(Problem(BAD_FORM))?;
    ensure!(
        count == 0 || (1024..=2_147_483_647).contains(&count),
        Problem("Enter a context window of at least 1024 tokens, or leave it blank.")
    );
    Ok(count)
}

pub(super) fn models(value: &Value, secret: &str) -> Result<Vec<String>> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for value in value.as_array().context(Problem(BAD_FORM))? {
        let model = text(value, 300, secret)?;
        if !model.is_empty() && seen.insert(model) {
            names.push(model.to_owned());
        }
        if names.len() == 500 {
            break;
        }
    }
    Ok(names)
}

pub(super) struct Draft {
    pub explicit: bool,
    pub row: Value,
    pub key: Option<Zeroizing<String>>,
    pub label: String,
    pub activate: bool,
    pub discover: bool,
}

impl Draft {
    pub(super) fn parse(src: &Value, validation: bool) -> Result<Self> {
        ensure!(
            src.is_object()
                && [
                    "headers",
                    "provider_options",
                    "account_id",
                    "credential_id",
                    "enabled",
                    "synthetic_auth",
                    "oauth",
                    "profile",
                    "key",
                    "secret"
                ]
                .iter()
                .all(|k| src.get(k).is_none())
                && src.get("api_key").is_none_or(Value::is_string)
                && ["make_default", "discover_models"]
                    .iter()
                    .all(|k| src.get(k).is_none_or(Value::is_boolean)),
            Problem(BAD_FORM)
        );
        let secret = field(src, "api_key");
        ensure!(
            secret.chars().count() <= 65536 && !secret.chars().any(char::is_control),
            Problem(BAD_FORM)
        );
        let name = text(&src["name"], 120, secret)?;
        let base = text(&src["base_url"], 2000, secret)?.trim_end_matches('/');
        let model = if validation && src.get("model").is_none() {
            ""
        } else {
            text(&src["model"], 300, secret)?
        };
        ensure!(
            !name.is_empty() && !base.is_empty() && (validation || !model.is_empty()),
            Problem(BAD_FORM)
        );
        let explicit = src.get("id").is_some();
        let provider = if explicit {
            let raw = text(&src["id"], 80, secret)?;
            ensure!(id(raw) && src["id"] == raw, Problem(BAD_FORM));
            raw.to_owned()
        } else {
            slug(name)
        };
        ensure!(
            secret.is_empty() || !provider.contains(secret),
            Problem(BAD_FORM)
        );
        let label = src
            .get("credential_label")
            .map(|v| text(v, 80, secret))
            .transpose()?
            .filter(|s| !s.is_empty())
            .unwrap_or("Endpoint key");
        let mut row = json!({
            "id":provider, "name":name, "base_url":base, "model":model,
            "context_length":context(&src["context_length"])?,
            "models":models(&src["models"], secret)?,
            "discover_models":src["discover_models"] != false
        });
        for field in ["api_style", "wire_transport"] {
            if let Some(value) = src.get(field) {
                row[field] = text(value, 32, secret)?.into();
            }
        }
        Ok(Self {
            explicit,
            row,
            key: (!secret.is_empty()).then(|| Zeroizing::new(secret.to_owned())),
            label: label.to_owned(),
            activate: src["make_default"] == true,
            discover: src["discover_models"] == true,
        })
    }

    pub(super) fn bind(&mut self, existing: Option<&Value>) -> Result<ChatProfile> {
        let name = field(&self.row, "id").to_owned();
        let profile = |row: &Value| {
            let mut provisional = row.clone();
            if field(row, "model").is_empty() {
                provisional["model"] = "validation".into();
            }
            let model = field(&provisional, "model").to_owned();
            ChatProfile::custom(
                &json!({"cloud":{"custom_endpoints":[provisional]}}),
                &name,
                &model,
            )
            .map_err(|_| Problem(BAD_FORM))
        };
        if let Some(stored) = existing {
            for key in ["api_style", "wire_transport"] {
                if self.row.get(key).is_none() && stored.get(key).is_some() {
                    self.row[key] = stored[key].clone();
                }
            }
            let prior = profile(stored)?;
            let next = profile(&self.row)?;
            ensure!(
                prior.base_url() == next.base_url()
                    && prior.endpoint() == next.endpoint()
                    && prior.wire_identity(&name, "") == next.wire_identity(&name, ""),
                Problem(NEW_ENDPOINT)
            );
        }
        let parsed = profile(&self.row)?;
        if let Some(key) = &self.key {
            parsed
                .clone()
                .with_api_key(key)
                .map_err(|_| Problem(BAD_FORM))?;
        }
        Ok(parsed)
    }
}

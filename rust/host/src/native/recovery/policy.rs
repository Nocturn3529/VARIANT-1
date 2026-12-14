use super::{field, Catalog};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fmt::{self, Write};
use variant1_host::models::ChatProfile;

pub(super) const PROFILES: [&str; 3] = ["internal_json", "internal_prose", "vision"];
const FIELDS: [&str; 5] = [
    "enabled",
    "max_attempts",
    "max_wait_seconds",
    "fallback_routes",
    "auxiliary_routes",
];
const ROUTE: [&str; 5] = [
    "mode",
    "provider",
    "model",
    "reasoning_effort",
    "reasoning_enabled",
];
const PROVIDER: &str =
    "A routing chain names an unavailable provider. Choose a supported provider.";
const EFFORT: &str =
    "A route's reasoning effort is unsupported. Choose a declared effort or inherit the route default.";
const TOGGLE: &str = "This model does not offer a reasoning switch.";
const EXPLICIT: &str = "recovery routes require explicit mode/provider/model";

#[derive(Debug)]
pub(super) struct Invalid(pub(super) &'static str);

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Invalid {}

#[derive(Debug)]
pub(super) struct Conflict;

impl fmt::Display for Conflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Routing settings changed. Refresh before saving your draft.")
    }
}

impl std::error::Error for Conflict {}

fn only(row: &Value, keys: &[&str]) -> bool {
    row.as_object()
        .is_some_and(|m| m.keys().all(|key| keys.contains(&key.as_str())))
}

fn bounded(value: &str, length: usize) -> bool {
    let text = value.trim();
    !text.is_empty()
        && value.chars().count() <= length
        && !text.chars().any(char::is_control)
        && !text.contains("://")
        && !["sk-", "ghp_", "github_pat_", "hf_", "AIza", "Bearer "]
            .iter()
            .any(|prefix| text.starts_with(prefix))
        && variant1_runtime::display::text(&text.into(), length, false) == text
}

fn routes(chain: Option<&Value>) -> Result<Vec<Value>> {
    let Some(value) = chain else {
        return Ok(Vec::new());
    };
    let rows = value
        .as_array()
        .filter(|chain| chain.len() <= 4)
        .ok_or(Invalid(
            "recovery chains must contain at most four explicit routes",
        ))?;
    let mut out = Vec::new();
    for row in rows {
        ensure!(
            only(row, &ROUTE),
            Invalid("unexpected recovery route field")
        );
        let mode = row.get("mode").map_or(Some("cloud"), Value::as_str);
        let provider = match (row.get("provider"), mode) {
            (None, Some("local")) => "local",
            (Some(Value::String(name)), _) => name,
            _ => return Err(Invalid(EXPLICIT).into()),
        };
        let model = row["model"].as_str().ok_or(Invalid(EXPLICIT))?;
        ensure!(
            matches!(mode, Some("cloud" | "local"))
                && (mode != Some("local") || provider == "local")
                && bounded(provider, 200)
                && bounded(model, 512),
            Invalid(EXPLICIT)
        );
        let mut route = json!({"mode":mode,"provider":provider.trim(),"model":model.trim()});
        if let Some(effort) = row.get("reasoning_effort") {
            ensure!(
                effort.as_str().is_some_and(|s| bounded(s, 32)),
                Invalid("recovery route effort must be a bounded string")
            );
            route["reasoning_effort"] = effort.clone();
        }
        if let Some(toggle) = row.get("reasoning_enabled") {
            ensure!(
                toggle.is_boolean() && row.get("reasoning_effort").is_none(),
                Invalid("choose a boolean reasoning switch or an effort for a recovery route")
            );
            route["reasoning_enabled"] = toggle.clone();
        }
        if !out.contains(&route) {
            out.push(route);
        }
    }
    Ok(out)
}

fn canonical(value: &Value, bytes: &mut String) -> Result<()> {
    match value {
        Value::Object(row) => {
            let mut keys = row.keys().collect::<Vec<_>>();
            keys.sort_unstable();
            bytes.push('{');
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    bytes.push(',');
                }
                bytes.push_str(&serde_json::to_string(key)?);
                bytes.push(':');
                canonical(&row[key], bytes)?;
            }
            bytes.push('}');
        }
        Value::Array(items) => {
            bytes.push('[');
            for (index, value) in items.iter().enumerate() {
                if index > 0 {
                    bytes.push(',');
                }
                canonical(value, bytes)?;
            }
            bytes.push(']');
        }
        Value::Number(n) if n.is_f64() => {
            let v = n.as_f64().ok_or(Invalid("Invalid wait budget."))?;
            if v != 0. && v.abs() < 1e-4 {
                let scientific = format!("{v:e}");
                let (mantissa, exp) = scientific
                    .split_once('e')
                    .ok_or(Invalid("Invalid wait budget."))?;
                write!(bytes, "{mantissa}e{:+03}", exp.parse::<i32>()?)?;
            } else {
                bytes.push_str(&serde_json::to_string(&v)?);
            }
        }
        _ => bytes.push_str(&serde_json::to_string(value)?),
    }
    Ok(())
}

fn revision(config: &Value) -> Result<String> {
    let mut raw = String::new();
    canonical(config, &mut raw)?;
    let mut ascii = String::with_capacity(raw.len());
    for unit in raw.encode_utf16() {
        if unit <= 126 {
            ascii.push(unit as u8 as char);
        } else {
            write!(ascii, "\\u{unit:04x}")?;
        }
    }
    Ok(format!("{:x}", Sha256::digest(ascii.as_bytes())))
}

fn validate(catalog: &Catalog, settings: &Value, route: &Value) -> Result<()> {
    let provider = field(route, "provider");
    let model = field(route, "model");
    let local = route["mode"] == "local";
    let builtin = ChatProfile::builtin_name(provider).is_some();
    ensure!(
        local
            || builtin
            || (provider.starts_with("custom-")
                && settings["cloud"]["custom_endpoints"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().take(64).any(|row| row["id"] == provider))),
        Invalid(PROVIDER)
    );
    let effort = route.get("reasoning_effort").and_then(Value::as_str);
    let toggle = route.get("reasoning_enabled").is_some();
    if effort.is_none() && !toggle {
        return Ok(());
    }
    let bare = json!({"mode":"cloud","provider":provider,"model":model});
    let options = catalog
        .snapshot()
        .resolve(&bare)
        .map(|entry| entry.reasoning_options());
    let valid = if let Some(options) = options {
        if let Some(effort) = effort {
            options["reasoning_efforts"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|e| e == effort))
        } else {
            options["reasoning_toggle"] == true
        }
    } else if let Ok(profile) = ChatProfile::builtin(provider, model) {
        match effort {
            Some(effort) => profile.reasoning_efforts().contains(&effort),
            None => profile.reasoning_toggle() && provider != "openrouter",
        }
    } else {
        false
    };
    ensure!(
        !local && valid,
        Invalid(if toggle { TOGGLE } else { EFFORT })
    );
    Ok(())
}

pub(in crate::native) struct Policy {
    pub(super) revision: String,
    pub(super) config: Value,
}

impl Policy {
    pub(super) fn stored(settings: &Value) -> Result<Self> {
        match &settings["provider_recovery"] {
            Value::Null => Self::normalize(&json!({})),
            value => Self::normalize(value),
        }
    }

    pub(super) fn save(catalog: &Catalog, msg: &Value, settings: &mut Value) -> Result<Self> {
        let current = Self::stored(settings)?;
        ensure!(msg["expected_revision"] == current.revision, Conflict);
        let next = Self::normalize(&msg["config"])?;
        let aux = next.config["auxiliary_routes"].as_object().unwrap();
        for chain in std::iter::once(&next.config["fallback_routes"]).chain(aux.values()) {
            for route in chain.as_array().unwrap() {
                validate(catalog, settings, route)?;
            }
        }
        settings["provider_recovery"] = next.config.clone();
        Ok(next)
    }

    fn normalize(raw: &Value) -> Result<Self> {
        ensure!(
            only(raw, &FIELDS),
            Invalid("Use the supported routing policy fields only.")
        );
        let enabled = raw
            .get("enabled")
            .map_or(Some(false), Value::as_bool)
            .ok_or(Invalid("provider_recovery.enabled must be boolean"))?;
        let attempts = raw
            .get("max_attempts")
            .map_or(Some(4), Value::as_u64)
            .filter(|n| (1..=12).contains(n))
            .ok_or(Invalid("provider recovery max_attempts must be 1..12"))?;
        let wait = raw
            .get("max_wait_seconds")
            .map_or(Some(60.0), Value::as_f64)
            .filter(|n| (0.0..=600.0).contains(n))
            .ok_or(Invalid("provider recovery max_wait_seconds must be 0..600"))?;
        let mut auxiliary = json!({});
        if let Some(rows) = raw.get("auxiliary_routes") {
            ensure!(
                only(rows, &PROFILES),
                Invalid("auxiliary_routes accepts named internal profiles only")
            );
            for (profile, chain) in rows.as_object().unwrap() {
                auxiliary[profile] = json!(routes(Some(chain))?);
            }
        }
        let routes = routes(raw.get("fallback_routes"))?;
        let config = json!({"enabled":enabled,"max_attempts":attempts,"max_wait_seconds":wait,
            "fallback_routes":routes,"auxiliary_routes":auxiliary});
        Ok(Self {
            revision: revision(&config)?,
            config,
        })
    }
}

use anyhow::{ensure, Context, Result};
use glob::Pattern;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use variant1_host::models::ChatProfile;

use super::field;

pub struct Catalog {
    pub providers: Value,
    pub default: Value,
    entries: HashMap<(String, String), Model>,
}

pub struct Model {
    pub profile: ChatProfile,
    pub limit: Option<u64>,
}

fn matches(row: &Value, key: &str, actual: &str) -> Result<bool> {
    let text = field(row, key);
    let pattern = if text.is_empty() { "*" } else { text };
    let normalized = |v: &str| v.trim().to_lowercase().replace('\\', "/");
    Ok(Pattern::new(&normalized(pattern))?.matches(&normalized(actual)))
}

fn qualified(settings: &Value, provider: &str, model: &str, adapter: &str) -> Result<bool> {
    let rules = settings
        .get("action_surface")
        .or_else(|| settings.get("astb"))
        .and_then(|surface| surface["support_matrix"].as_array());
    let mut accepted = false;
    for rule in rules.into_iter().flatten() {
        if field(rule, "profile").is_empty()
            || !matches(rule, "profile", "trusted-local.v1")?
            || !matches(rule, "provider", provider)?
            || !matches(rule, "model", model)?
            || !matches(rule, "adapter", adapter)?
        {
            continue;
        }
        if !matches!(
            field(rule, "status").to_lowercase().as_str(),
            "canary" | "developer" | "qualified"
        ) {
            return Ok(false);
        }
        accepted = true;
    }
    Ok(accepted)
}

impl Catalog {
    pub fn load(profile: &Path) -> Result<Self> {
        let path = profile.join("config/llm_config.json");
        let settings = match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("invalid model configuration")?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => json!({}),
            Err(err) => return Err(err.into()),
        };
        Self::from_settings(&settings)
    }

    fn from_settings(settings: &Value) -> Result<Self> {
        let mut entries = HashMap::new();
        let mut providers = Vec::new();
        let mut seen = HashSet::new();
        let cloud = &settings["cloud"];
        for item in cloud["custom_endpoints"]
            .as_array()
            .into_iter()
            .flatten()
            .take(64)
        {
            let id = field(item, "id");
            if !id.starts_with("custom-") || id.chars().count() > 80 {
                continue;
            }
            ensure!(seen.insert(id), "duplicate provider identity");
            let limit = item["context_length"].as_u64().filter(|v| *v > 0);
            let mut models = Vec::new();
            let mut ids = HashSet::new();
            let options = std::iter::once(&item["model"])
                .chain(item["models"].as_array().into_iter().flatten().take(500));
            for name in options.filter_map(Value::as_str) {
                if name.trim() != name
                    || name.is_empty()
                    || name.chars().count() > 300
                    || !ids.insert(name)
                {
                    continue;
                }
                let base = field(item, "base_url");
                let (profile, adapter) = match field(item, "api_style") {
                    "openai" | "" => (
                        ChatProfile::custom(settings, id, name),
                        "openai.chat_completions",
                    ),
                    "anthropic" => (ChatProfile::anthropic(base, name), "anthropic.messages"),
                    "gemini" => (ChatProfile::gemini(base, name), "gemini.generate_content"),
                    _ => continue,
                };
                let Ok(profile) = profile else { continue };
                if !profile.is_loopback() || !qualified(settings, id, name, adapter)? {
                    continue;
                }
                models.push(json!({"id":name,"label":name,"selectable":true,"context_length":limit,
                    "reasoning_efforts":profile.reasoning_efforts(),"default_reasoning_effort":profile.default_reasoning_effort()}));
                entries.insert((id.to_owned(), name.to_owned()), Model { profile, limit });
            }
            if !models.is_empty() {
                let label = item["name"]
                    .as_str()
                    .filter(|text| !text.is_empty())
                    .unwrap_or(id);
                providers.push(
                    json!({"id":id,"name":label,"mode":"cloud","configured":true,"models":models}),
                );
            }
        }
        let mut catalog = Self {
            providers: Value::Array(providers),
            default: Value::Null,
            entries,
        };
        if settings["mode"] == "cloud" {
            let provider = field(cloud, "provider");
            let model = cloud[format!("{provider}_model")]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(field(cloud, "model"));
            let route = json!({"mode":"cloud","provider":provider,"model":model});
            if catalog.resolve(&route).is_some() {
                catalog.default = route
            }
        }
        Ok(catalog)
    }

    pub fn resolve(&self, route: &Value) -> Option<&Model> {
        if route["mode"] != "cloud"
            || !route["reasoning_enabled"].is_null()
            || !(route["reasoning_effort"].is_string() || route["reasoning_effort"].is_null())
        {
            return None;
        }
        self.entries
            .get(&(
                field(route, "provider").to_owned(),
                field(route, "model").to_owned(),
            ))
            .filter(|model| {
                let effort = field(route, "reasoning_effort");
                effort.is_empty() || model.profile.reasoning_efforts().contains(&effort)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn requires_explicit_qualification_and_honors_denials() {
        let mut cfg = json!({"mode":"cloud","cloud":{"provider":"custom-local","model":"demo-a","custom_endpoints":[
            {"id":"custom-local","base_url":"http://127.0.0.1:5000/v1","model":"demo-a","models":["demo-b"]},
            {"id":"custom-remote","base_url":"https://example.invalid/v1","model":"demo-a"}]}});
        assert!(Catalog::from_settings(&cfg).unwrap().entries.is_empty());
        cfg["action_surface"] = json!({"support_matrix":[
            {"profile":"trusted-local.v1","model":"demo-*","adapter":"openai.*","status":"developer"},
            {"profile":"trusted-local.v1","model":"demo-b","status":"revoked"}]});
        let selected = Catalog::from_settings(&cfg).unwrap();
        assert_eq!(selected.entries.len(), 1);
        assert_eq!(selected.default["model"], "demo-a");
        cfg["cloud"]["model"] = json!("demo-b");
        assert_eq!(Catalog::from_settings(&cfg).unwrap().default, Value::Null);
    }
}

mod controls;

use super::builtin::{Builtin, PROVIDERS};
use super::ChatProfile;
use anyhow::{ensure, Context, Result};
use controls::{Controls, Selection};
use glob::Pattern;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;

const MAX_MODELS: usize = 500;

pub struct ModelCatalog {
    pub providers: Value,
    pub default: Value,
    entries: HashMap<String, HashMap<String, CatalogModel>>,
}

pub struct CatalogModel {
    pub profile: ChatProfile,
    pub limit: Option<u64>,
    controls: Controls,
}

struct Rule {
    provider: Pattern,
    model: Pattern,
    adapter: Pattern,
    accepted: bool,
}

fn field<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default().trim()
}

fn normalized(s: &str) -> String {
    s.trim().to_lowercase().replace('\\', "/")
}

fn rules(settings: &Value) -> Result<Vec<Rule>> {
    let rows = settings
        .get("action_surface")
        .or_else(|| settings.get("astb"))
        .and_then(|section| section["support_matrix"].as_array());
    let mut rules = Vec::new();
    for row in rows.into_iter().flatten() {
        let pattern = |key| {
            let raw = field(row, key);
            Pattern::new(&normalized(if raw.is_empty() { "*" } else { raw }))
        };
        if field(row, "profile").is_empty() || !pattern("profile")?.matches("trusted-local.v1") {
            continue;
        }
        for key in ["provider", "model", "adapter"] {
            ensure!(
                row.get(key).is_none_or(Value::is_string),
                "invalid model support filter"
            );
        }
        rules.push(Rule {
            provider: pattern("provider")?,
            model: pattern("model")?,
            adapter: pattern("adapter")?,
            accepted: matches!(
                field(row, "status").to_ascii_lowercase().as_str(),
                "developer" | "canary" | "qualified"
            ),
        });
    }
    Ok(rules)
}

fn qualified(rules: &[Rule], provider: &str, profile: &ChatProfile) -> bool {
    let provider = normalized(provider);
    let model = normalized(profile.model());
    let mut found = false;
    for rule in rules {
        if rule.provider.matches(&provider)
            && rule.model.matches(&model)
            && rule.adapter.matches(profile.adapter())
        {
            if !rule.accepted {
                return false;
            }
            found = true;
        }
    }
    found
}

fn configured_model<'a>(cloud: &'a Value, id: &str) -> Option<&'a str> {
    cloud[format!("{id}_model")]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            (field(cloud, "provider") == id)
                .then(|| field(cloud, "model"))
                .filter(|v| !v.is_empty())
        })
}

fn positive(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|n| *n > 0)
}

fn context_limit(cloud: &Value, provider: &str, model: &str, source: &Value) -> Option<u64> {
    let options = &cloud["provider_options"][provider];
    let path = format!("{provider}/{model}");
    for map in [&options["context_windows"], &cloud["context_windows"]] {
        for key in [model, &path, provider] {
            if let Some(value) = positive(&map[key]) {
                return Some(value);
            }
        }
    }
    for key in ["context_window_tokens", "context_window"] {
        if let Some(value) = positive(&options[key]) {
            return Some(value);
        }
    }
    for key in ["context_length", "context_window", "inputTokenLimit"] {
        if let Some(value) = source[key]
            .as_u64()
            .filter(|v| (1..=2_147_483_647).contains(v))
        {
            return Some(value);
        }
    }
    if provider.starts_with("custom-") {
        return None;
    }
    let lower = model.to_ascii_lowercase();
    for (family, limit) in [
        ("gemini", 1_048_576),
        ("claude", 200_000),
        ("gpt-4.1", 1_047_576),
        ("gpt-4o", 128_000),
        ("gpt-4-turbo", 128_000),
        ("gpt-5", 400_000),
        ("grok", 131_072),
        ("deepseek", 65_536),
        ("qwen", 131_072),
        ("kimi", 131_072),
        ("minimax", 131_072),
        ("glm-", 131_072),
    ] {
        let matched = if family == "gpt-5" {
            lower.starts_with(family)
        } else {
            lower.contains(family)
        };
        if matched {
            return Some(limit);
        }
    }
    None
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && name.chars().count() <= 300
        && !name.chars().any(char::is_control)
}

#[derive(Default)]
struct Group {
    rows: Vec<Value>,
    entries: HashMap<String, CatalogModel>,
}

impl Group {
    fn add(
        &mut self,
        cloud: &Value,
        rules: &[Rule],
        id: &str,
        profile: ChatProfile,
        source: &Value,
    ) {
        let name = profile.model();
        if self.entries.contains_key(name)
            || !profile.is_loopback()
            || !qualified(rules, id, &profile)
        {
            return;
        }
        let controls = Controls::new(&profile, source);
        let limit = context_limit(cloud, id, name, source);
        let mut row = json!({"id":name, "label":name, "selectable":true, "context_length":limit});
        controls.write(&mut row);
        self.rows.push(row);
        self.entries.insert(
            name.to_owned(),
            CatalogModel {
                profile,
                limit,
                controls,
            },
        );
    }

    fn builtin(cloud: &Value, rules: &[Rule], provider: &Builtin) -> Self {
        let mut group = Self::default();
        let id = provider.id;
        let options = &cloud["provider_options"][id];
        let base = field(options, "base_url");
        if options["synthetic_auth"] != true
            || base.is_empty()
            || options.get("enabled").is_some_and(|v| v != true)
            || options
                .get("profile")
                .is_some_and(|v| !v.as_object().is_some_and(|o| o.is_empty()))
        {
            return group;
        }
        let selected = configured_model(cloud, id);
        let fallback = selected.map(Value::from);
        let models = match options.get("models") {
            Some(Value::Array(rows)) => rows.as_slice(),
            None => fallback.as_slice(),
            _ => return group,
        };
        for item in models.iter().take(MAX_MODELS) {
            let Some(name) = item
                .as_str()
                .or_else(|| item["id"].as_str())
                .filter(|v| valid_name(v))
            else {
                continue;
            };
            let Ok(profile) = ChatProfile::builtin_loopback(id, name, base) else {
                continue;
            };
            if let Ok(profile) = profile.with_api_key("variant1-loopback-fixture") {
                group.add(cloud, rules, id, profile, item);
            }
        }
        if let Some(name) = selected {
            first(&mut group.rows, name);
        }
        group
    }

    fn custom(cloud: &Value, rules: &[Rule], id: &str, options: &Value) -> Self {
        let mut group = Self::default();
        let names = std::iter::once(&options["model"]).chain(
            options["models"]
                .as_array()
                .into_iter()
                .flatten()
                .take(MAX_MODELS),
        );
        for name in names.filter_map(Value::as_str).filter(|v| valid_name(v)) {
            if let Ok(profile) = ChatProfile::custom_endpoint(options, name) {
                group.add(cloud, rules, id, profile, options);
            }
        }
        group
    }
}

fn first(rows: &mut [Value], id: &str) {
    if let Some(index) = rows.iter().position(|v| v["id"] == id) {
        rows[..=index].rotate_right(1);
    }
}

impl ModelCatalog {
    pub fn load(profile: &Path) -> Result<Self> {
        let path = profile.join("config/llm_config.json");
        let settings = match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("invalid model configuration")?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => json!({}),
            Err(err) => return Err(err.into()),
        };
        Self::from_settings(&settings)
    }

    pub fn from_settings(settings: &Value) -> Result<Self> {
        let rules = rules(settings)?;
        let cloud = &settings["cloud"];
        let mut providers = Vec::new();
        let mut entries = HashMap::new();
        let mut seen = HashSet::new();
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
            let group = Group::custom(cloud, &rules, id, item);
            if !group.entries.is_empty() {
                let name = item["name"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(id);
                providers.push(json!({"id":id,"name":name,"mode":"cloud","configured":true,"models":group.rows}));
                entries.insert(id.to_owned(), group.entries);
            }
        }
        for provider in PROVIDERS {
            let group = Group::builtin(cloud, &rules, provider);
            if !group.entries.is_empty() {
                providers.push(json!({
                    "id":provider.id,"name":provider.name,"mode":"cloud","configured":true,
                    "models":group.rows,"supports_reasoning":provider.reasoning,"supports_vision":provider.vision,
                    "discovery":"seed","warning":""
                }));
                entries.insert(provider.id.to_owned(), group.entries);
            }
        }
        providers.sort_by_cached_key(|row| field(row, "name").to_lowercase());
        let mut catalog = Self {
            providers: Value::Array(providers),
            default: Value::Null,
            entries,
        };
        if settings["mode"] == "cloud" {
            let provider = field(cloud, "provider");
            if let Some(model) = configured_model(cloud, provider) {
                let route = json!({"mode":"cloud","provider":provider,"model":model});
                if let Some(normalized) = catalog.normalized_route(&route) {
                    catalog.default = if provider.starts_with("custom-") {
                        route
                    } else {
                        normalized
                    };
                }
            }
        }
        Ok(catalog)
    }

    pub fn len(&self) -> usize {
        self.entries.values().map(HashMap::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn providers_for(&self, current: &Value) -> Value {
        let mut providers = self.providers.clone();
        if let Some(rows) = providers.as_array_mut() {
            let id = field(current, "provider");
            first(rows, id);
            if let Some(row) = rows.first_mut().filter(|row| row["id"] == id) {
                if let Some(models) = row["models"].as_array_mut() {
                    first(models, field(current, "model"));
                }
            }
        }
        providers
    }

    fn select(&self, route: &Value, restore: bool) -> Option<(&CatalogModel, Selection)> {
        if route["mode"] != "cloud" {
            return None;
        }
        let model = self
            .entries
            .get(field(route, "provider"))?
            .get(field(route, "model"))?;
        let selected = model.controls.select(route, restore)?;
        Some((model, selected))
    }

    pub fn resolve(&self, route: &Value) -> Option<&CatalogModel> {
        self.select(route, true).map(|(entry, _)| entry)
    }

    pub fn normalized_route(&self, route: &Value) -> Option<Value> {
        let (model, selected) = self.select(route, false)?;
        let mut result = json!({"mode":"cloud","provider":field(route,"provider"),"model":model.profile.model()});
        selected.write(&mut result);
        Some(result)
    }

    pub fn profile_for(&self, route: &Value) -> Option<ChatProfile> {
        let (model, selected) = self.select(route, true)?;
        selected.apply(model.profile.clone())
    }
}

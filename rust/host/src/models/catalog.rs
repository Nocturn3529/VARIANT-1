mod controls;
mod google;
#[cfg(test)]
mod google_tests;
mod workspace;

use super::builtin::{Builtin, PROVIDERS, SUBSCRIPTIONS};
use super::discovery::{context_length, detail};
use super::{ChatProfile, ModelAccess};
use anyhow::{ensure, Context, Result};
use controls::{Controls, Selection};
use glob::Pattern;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

pub(super) const MAX_MODELS: usize = 500;
const MINIMAX_MODELS: [&str; 3] = ["MiniMax-M4", "MiniMax-M3.1-Flash", "MiniMax-M3"];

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

impl CatalogModel {
    pub fn reasoning_options(&self) -> Value {
        let mut options = json!({});
        self.controls.write(&mut options);
        options
    }
}

pub(super) struct Rule {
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

pub(super) fn rules(settings: &Value) -> Result<Vec<Rule>> {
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

pub(super) fn qualified(rules: &[Rule], provider: &str, model: &str, adapter: &str) -> bool {
    qualification(rules, provider, model, adapter) == Some(true)
}

fn qualification(rules: &[Rule], provider: &str, model: &str, adapter: &str) -> Option<bool> {
    let provider = normalized(provider);
    let model = normalized(model);
    let mut found = None;
    for rule in rules {
        if rule.provider.matches(&provider)
            && rule.model.matches(&model)
            && rule.adapter.matches(adapter)
        {
            if !rule.accepted {
                return Some(false);
            }
            found = Some(true);
        }
    }
    found
}

pub(super) fn configured_model<'a>(cloud: &'a Value, id: &str) -> Option<&'a str> {
    if id == super::foundry::ID {
        return super::foundry::configured(cloud).map(|(_, model)| model);
    }
    cloud[format!("{id}_model")]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            (field(cloud, "provider") == id)
                .then(|| field(cloud, "model"))
                .filter(|v| !v.is_empty())
        })
        .or_else(|| ChatProfile::subscription_default(id))
}

fn positive(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| {
            let number = value.as_number()?;
            let n = number.as_f64()?;
            (number.is_f64() && n >= 1.0 && n < u64::MAX as f64).then_some(n as u64)
        })
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|n| *n > 0)
}

fn context_limit(
    cloud: &Value,
    provider: &str,
    model: &str,
    source: &Value,
    live: Option<&Value>,
) -> Option<u64> {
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
    if let Some(value) = context_length(source) {
        return Some(value);
    }
    let reported = live.and_then(context_length);
    let known = family_limit(provider, model);
    match (known, reported) {
        (Some(limit), Some(value)) if !source.is_null() => Some(limit.min(value)),
        _ => reported.or(known),
    }
}

fn family_limit(provider: &str, model: &str) -> Option<u64> {
    if provider.starts_with("custom-") {
        return None;
    }
    let lower = model.to_ascii_lowercase();
    if provider == super::builtin::CODEX {
        return Some(if lower.starts_with("gpt-5.6") || lower == "gpt-5.5" {
            272_000
        } else {
            128_000
        });
    }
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

pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 1200
        && name.trim() == name
        && name.chars().count() <= 300
        && !name.chars().any(char::is_control)
}

#[derive(Default)]
struct Checked<'a> {
    names: Vec<&'a str>,
    rows: HashMap<&'a str, Value>,
}

impl<'a> Checked<'a> {
    fn new(
        cloud: &Value,
        id: &str,
        endpoint: Option<&Value>,
        discovered: &'a BTreeMap<String, Vec<Value>>,
    ) -> Self {
        let mut checked = Self::default();
        let options = &cloud["provider_options"][id];
        if options.get("discover_models").is_some_and(|v| v != true)
            || endpoint.is_some_and(|row| row["discover_models"] != true)
            || (options["synthetic_auth"] == true
                && ["keys", "credential_pools", "oauth"]
                    .iter()
                    .any(|key| cloud[key].get(id).is_some()))
        {
            return checked;
        }
        for row in discovered.get(id).into_iter().flatten().take(MAX_MODELS) {
            let Some(name) = row["id"].as_str().filter(|name| valid_name(name)) else {
                continue;
            };
            checked.rows.entry(name).or_insert_with(|| {
                checked.names.push(name);
                detail(id, name, row)
            });
        }
        checked
    }
}

#[derive(Default)]
struct Group {
    rows: Vec<Value>,
    entries: HashMap<String, CatalogModel>,
    live: bool,
}

impl Group {
    fn add(
        &mut self,
        cloud: &Value,
        rules: &[Rule],
        id: &str,
        profile: ChatProfile,
        source: &Value,
        observed: Option<&Value>,
    ) {
        let name = profile.model();
        let native_key = profile.needs_credential()
            && match (id, profile.adapter()) {
                ("anthropic", "anthropic.messages") => normalized(name).starts_with("claude-"),
                ("gemini", "gemini.generate_content") => normalized(name).starts_with("gemini-"),
                ("minimax" | "minimax-cn", "anthropic.messages") => {
                    !profile.is_loopback() && MINIMAX_MODELS.contains(&name)
                }
                ("opencode-go", _) => {
                    !profile.is_loopback() && observed.is_some() && super::chatgpt::slug(name)
                }
                (_, "anthropic.messages") => ChatProfile::subscription_base(id).is_some(),
                _ => false,
            };
        let supported = match id {
            crate::credentials::subscription::CHATGPT => {
                profile.adapter() == super::chatgpt::ADAPTER
                    && [super::chatgpt::ADAPTER, "openai.responses"]
                        .iter()
                        .all(|adapter| qualification(rules, id, name, adapter) != Some(false))
            }
            crate::credentials::subscription::WORKSPACE => {
                workspace::supported(rules, name, profile.adapter())
            }
            google::PROVIDER => google::supported(rules, name, profile.adapter()),
            _ => qualification(rules, id, name, profile.adapter()).unwrap_or(native_key),
        };
        if self.entries.contains_key(name)
            || (!profile.is_loopback() && !profile.needs_credential())
            || !supported
        {
            return;
        }
        self.live |= observed.is_some();
        let controls = Controls::new(
            &profile,
            observed
                .filter(|row| {
                    source.is_null() || (source.is_string() && row.get("reasoning").is_some())
                })
                .unwrap_or(source),
        );
        let limit = context_limit(cloud, id, name, source, observed);
        let mut row = json!({"id":name, "label":name, "selectable":true, "context_length":limit});
        if id == crate::credentials::subscription::CHATGPT {
            row["label"] = source["label"].clone();
            if let Some(vision) = source["vision"].as_bool() {
                row["vision"] = vision.into();
            }
        }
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

    fn builtin(
        settings: &Value,
        rules: &[Rule],
        provider: &Builtin,
        access: Option<&ModelAccess>,
        discovered: &BTreeMap<String, Vec<Value>>,
    ) -> Self {
        let mut group = Self::default();
        let cloud = &settings["cloud"];
        let id = provider.id;
        if let Some(base) = workspace::destination(id) {
            return workspace::group(settings, rules, access, discovered, id, base);
        }
        let options = &cloud["provider_options"][id];
        let base = match options.get("base_url") {
            Some(Value::String(raw)) if !raw.is_empty() && raw.trim() == raw => {
                raw.trim_end_matches('/')
            }
            None => provider.base,
            _ => return group,
        };
        if (!options.is_null() && !options.is_object())
            || options
                .get("synthetic_auth")
                .is_some_and(|flag| !flag.is_boolean())
            || options.get("enabled").is_some_and(|v| v != true)
            || options
                .get("profile")
                .is_some_and(|v| !v.as_object().is_some_and(|o| o.is_empty()))
        {
            return group;
        }
        let fixed = base == provider.base;
        let subscription = crate::credentials::subscription::available(cloud, id);
        let grant = if options["synthetic_auth"] == true {
            if fixed
                || subscription
                || id == super::builtin::XAI
                    && (!crate::credentials::subscription::permits_key(cloud, id)
                        || ["keys", "credential_pools", "oauth"]
                            .iter()
                            .any(|name| cloud[name].get(id).is_some()))
            {
                return group;
            }
            None
        } else {
            let Some(grant) = access.and_then(|a| a.grant(settings, id, base, fixed)) else {
                return group;
            };
            if grant.principal.is_some() != subscription {
                return group;
            }
            Some(grant)
        };
        let selected = configured_model(cloud, id);
        let mut fallback = selected.map(Value::from).into_iter().collect::<Vec<_>>();
        // Neither region advertises a documented M Plan model-list request.
        // Suggest supported text models only. Keep explicit overrides intact
        // and never select or use one simply because a key was saved.
        if fixed && matches!(id, "minimax" | "minimax-cn") && options.get("models").is_none() {
            fallback.extend(
                MINIMAX_MODELS
                    .into_iter()
                    .filter(|id| Some(*id) != selected)
                    .map(|id| json!({"id":id, "context_length":1_000_000})),
            );
        }
        let models = match options.get("models") {
            Some(Value::Array(rows)) => rows.as_slice(),
            None => fallback.as_slice(),
            _ => return group,
        };
        let checked = Checked::new(cloud, id, None, discovered);
        let seeds = models.iter().take(MAX_MODELS).filter_map(|item| {
            let name = item
                .as_str()
                .or_else(|| item["id"].as_str())
                .filter(|v| valid_name(v))?;
            Some((name, item))
        });
        let extra = checked
            .names
            .iter()
            .copied()
            .filter(|_| options.get("models").is_none())
            .map(|name| (name, &Value::Null));
        for (name, item) in seeds.chain(extra) {
            if group.entries.len() == MAX_MODELS {
                break;
            }
            let profile = if subscription {
                ChatProfile::subscription(id, name)
            } else if fixed {
                ChatProfile::builtin(id, name)
            } else {
                ChatProfile::builtin_loopback(id, name, base)
            };
            let Ok(mut profile) = profile else {
                continue;
            };
            if let Some(grant) = &grant {
                profile.grant = Some(grant.clone());
            } else {
                let Ok(fixture) = profile.with_api_key("variant1-loopback-fixture") else {
                    continue;
                };
                profile = fixture;
            }
            group.add(cloud, rules, id, profile, item, checked.rows.get(name));
        }
        if let Some(name) = selected {
            first(&mut group.rows, name);
        }
        group
    }

    fn foundry(settings: &Value, access: Option<&ModelAccess>, rules: &[Rule]) -> Option<Self> {
        let cloud = &settings["cloud"];
        let id = super::foundry::ID;
        let mut profile = super::foundry::profile(cloud)?;
        profile.grant = Some(access?.grant(settings, id, profile.base_url(), false)?);
        let mut group = Self::default();
        group.add(cloud, rules, id, profile, &Value::Null, None);
        (!group.entries.is_empty()).then_some(group)
    }

    fn desktop(
        settings: &Value,
        access: Option<&ModelAccess>,
        rules: &[Rule],
        provider: super::DesktopProvider,
        discovered: &BTreeMap<String, Vec<Value>>,
    ) -> Self {
        let mut group = Self::default();
        let cloud = &settings["cloud"];
        if !provider.enabled(cloud) {
            return group;
        }
        let id = provider.id();
        let grant = if provider.uses_key(cloud) {
            let Some(grant) =
                access.and_then(|auth| auth.grant(settings, id, provider.base(), true))
            else {
                return group;
            };
            Some(grant)
        } else {
            None
        };
        let allowed = cloud["provider_options"][id]["models"].as_array();
        let checked = Checked::new(cloud, id, None, discovered);
        for name in checked.names {
            let source = if let Some(models) = allowed {
                let Some(item) = models
                    .iter()
                    .find(|m| m.as_str().or_else(|| m["id"].as_str()) == Some(name))
                else {
                    continue;
                };
                item
            } else {
                &Value::Null
            };
            let Some(observed) = checked.rows.get(name) else {
                continue;
            };
            if let Ok(mut profile) = provider.profile(name, observed) {
                profile.grant = grant.clone();
                group.add(cloud, rules, id, profile, source, Some(observed));
            }
        }
        group
    }

    fn custom(
        settings: &Value,
        rules: &[Rule],
        id: &str,
        options: &Value,
        access: Option<&ModelAccess>,
        discovered: &BTreeMap<String, Vec<Value>>,
    ) -> Self {
        let mut group = Self::default();
        let cloud = &settings["cloud"];
        let configured = ["keys", "credential_pools", "oauth"]
            .iter()
            .any(|key| cloud[key].get(id).is_some());
        if (configured && access.is_none()) || !ChatProfile::custom_allowed(cloud, id, options) {
            return group;
        }
        let grant = if let Some(access) = access.filter(|a| configured || a.configured(id)) {
            if [options, &cloud["provider_options"][id]]
                .iter()
                .any(|row| row.get("synthetic_auth").is_some_and(|flag| flag != false))
            {
                return group;
            }
            let Some(grant) = access.grant(
                settings,
                id,
                options["base_url"].as_str().unwrap_or_default(),
                false,
            ) else {
                return group;
            };
            Some(grant)
        } else {
            None
        };
        let checked = Checked::new(cloud, id, Some(options), discovered);
        let names = std::iter::once(&options["model"]).chain(
            options["models"]
                .as_array()
                .into_iter()
                .flatten()
                .take(MAX_MODELS),
        );
        for name in names.filter_map(Value::as_str).filter(|v| valid_name(v)) {
            if let Ok(mut profile) = ChatProfile::custom_endpoint(options, name) {
                profile.grant = grant.clone();
                group.add(cloud, rules, id, profile, options, checked.rows.get(name));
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
    pub fn endpoint_fingerprint(id: &str) -> String {
        format!("{:x}", Sha256::digest(id.trim().to_ascii_lowercase()))
    }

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
        Self::build(settings, None)
    }

    pub(super) fn build(settings: &Value, access: Option<&ModelAccess>) -> Result<Self> {
        Self::with_discovered(settings, access, &BTreeMap::new())
    }

    pub fn with_discovered(
        settings: &Value,
        access: Option<&ModelAccess>,
        discovered: &BTreeMap<String, Vec<Value>>,
    ) -> Result<Self> {
        let rules = rules(settings)?;
        let cloud = &settings["cloud"];
        let mut providers = Vec::new();
        let mut entries = HashMap::new();
        let mut seen = HashSet::new();
        let retired = cloud
            .get("retired_custom_endpoint_ids")
            .map(|rows| {
                rows.as_object()
                    .context("invalid retired endpoint registry")
            })
            .transpose()?;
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
            if retired.is_some_and(|rows| rows.contains_key(&Self::endpoint_fingerprint(id))) {
                continue;
            }
            ensure!(seen.insert(id), "duplicate provider identity");
            let group = Group::custom(settings, &rules, id, item, access, discovered);
            if !group.entries.is_empty() {
                let name = item["name"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(id);
                let mut row = json!({"id":id,"name":name,"mode":"cloud","configured":true,"models":group.rows});
                if group.live {
                    row["discovery"] = json!("live");
                }
                providers.push(row);
                entries.insert(id.to_owned(), group.entries);
            }
        }
        for provider in PROVIDERS.iter().chain(SUBSCRIPTIONS) {
            let group = Group::builtin(settings, &rules, provider, access, discovered);
            if !group.entries.is_empty() {
                providers.push(json!({
                    "id":provider.id,"name":provider.name,"mode":"cloud","configured":true,
                    "models":group.rows,"supports_reasoning":provider.reasoning,"supports_vision":provider.vision,
                    "discovery":if group.live {"live"} else {"seed"},"warning":""
                }));
                entries.insert(provider.id.to_owned(), group.entries);
            }
        }
        if let Some(group) = Group::foundry(settings, access, &rules) {
            providers.push(json!({
                "id":super::foundry::ID,"name":super::foundry::NAME,"mode":"cloud",
                "configured":true,"models":group.rows,"supports_reasoning":false,
                "supports_vision":false,"discovery":"seed","warning":""
            }));
            entries.insert(super::foundry::ID.to_owned(), group.entries);
        }
        for helper in super::DesktopProvider::all() {
            let group = Group::desktop(settings, access, &rules, helper, discovered);
            if !group.entries.is_empty() {
                providers.push(
                    json!({"id":helper.id(),"name":helper.name(),"mode":"cloud","configured":true,
                    "models":group.rows,"supports_reasoning":helper!=super::DesktopProvider::LmStudio,"supports_vision":helper!=super::DesktopProvider::LmStudio,
                    "discovery":"live","warning":""}),
                );
                entries.insert(helper.id().to_owned(), group.entries);
            }
        }
        providers.sort_by_cached_key(|row| field(row, "name").to_lowercase());
        let mut catalog = Self {
            providers: Value::Array(providers),
            default: Value::Null,
            entries,
        };
        let provider = field(cloud, "provider");
        if settings["mode"] == "cloud" && workspace::destination(provider).is_none() {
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

    /// A previously stored subscription may still be disconnected from Settings.
    /// Only authorized identities can be selected in the running application.
    pub fn direct_routes(mut self) -> Self {
        self.entries.retain(|_, group| {
            group.retain(|_, model| {
                !model
                    .profile
                    .grant
                    .as_ref()
                    .is_some_and(super::access::Grant::legacy_subscription)
            });
            !group.is_empty()
        });
        if let Some(groups) = self.providers.as_array_mut() {
            groups.retain(|group| self.entries.contains_key(field(group, "id")));
        }
        if !self.entries.contains_key(field(&self.default, "provider")) {
            self.default = Value::Null;
        }
        self
    }

    pub fn providers_for(&self, current: &Value) -> Value {
        let mut providers = self.providers.clone();
        if let Some(rows) = providers.as_array_mut() {
            let id = field(current, "provider");
            first(rows, id);
            if let Some(row) = rows
                .first_mut()
                .filter(|row| row["id"] == id && id != crate::credentials::subscription::CHATGPT)
            {
                if let Some(models) = row["models"].as_array_mut() {
                    first(models, field(current, "model"));
                }
            }
        }
        providers
    }

    fn select(&self, route: &Value, restore: bool) -> Option<(&CatalogModel, Selection)> {
        if route["mode"] != "cloud"
            || ["account_id", "credential_id"]
                .iter()
                .any(|key| route.get(key).is_some_and(|v| v != ""))
        {
            return None;
        }
        let provider = field(route, "provider");
        let name = field(route, "model");
        if matches!(
            provider,
            google::PROVIDER | crate::credentials::subscription::CHATGPT
        ) && (route["provider"] != provider || route["model"] != name)
        {
            return None;
        }
        let model = self.entries.get(provider)?.get(name)?;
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

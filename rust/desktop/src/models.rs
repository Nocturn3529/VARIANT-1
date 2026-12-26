use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs, io,
    path::Path,
    time::{Duration, Instant},
};
use uuid::Uuid;

const RECENT: usize = 10;
const PICKER: &str = "model-picker-v1.json";
const MAX_BYTES: u64 = 1024 * 1024;

#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Debug)]
pub struct ModelKey {
    pub mode: String,
    pub provider: String,
    pub model: String,
}

impl ModelKey {
    pub fn matches(&self, route: &Value) -> bool {
        route["model"] == self.model
            && route["mode"].as_str().is_none_or(|s| s == self.mode)
            && (route["provider"] == self.provider
                || self.mode == "local" && route["mode"] == "local")
    }
}

#[derive(Default, PartialEq, Clone, Debug)]
pub enum Filter {
    #[default]
    All,
    Favorites,
    Recent,
    Provider(String),
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub favorites: HashSet<ModelKey>,
    pub recent: Vec<ModelKey>,
}

impl Preferences {
    pub fn load(profile: &Path) -> Self {
        let path = profile.join(PICKER);
        let mut prefs: Self = fs::symlink_metadata(&path)
            .ok()
            .filter(|info| info.is_file() && info.len() <= MAX_BYTES)
            .and_then(|_| fs::read(path).ok())
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default();
        prefs.recent.truncate(RECENT);
        prefs
    }

    pub fn save(&self, profile: &Path) -> io::Result<()> {
        let mut temp = tempfile::NamedTempFile::new_in(profile)?;
        serde_json::to_writer(temp.as_file_mut(), self)?;
        if temp.as_file().metadata()?.len() > MAX_BYTES {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        temp.persist(profile.join(PICKER))?;
        Ok(())
    }

    pub fn toggle(&mut self, key: &ModelKey) {
        if !self.favorites.remove(key) {
            self.favorites.insert(key.clone());
        }
    }

    pub fn remember(&mut self, key: ModelKey) {
        self.recent.retain(|previous| previous != &key);
        self.recent.insert(0, key);
        self.recent.truncate(RECENT);
    }

    pub fn results(
        &self,
        catalog: &[Choice],
        search: &str,
        filter: &Filter,
        current: &Value,
    ) -> Vec<usize> {
        let terms = search
            .split_whitespace()
            .map(normalize)
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>();
        let needle = terms.concat();
        let mut entries = Vec::new();
        for (idx, choice) in catalog.iter().enumerate() {
            if !terms.iter().all(|term| choice.words.contains(term)) {
                continue;
            }
            let favorite = self.favorites.contains(&choice.key);
            let recent = self.recent.iter().position(|key| *key == choice.key);
            match filter {
                Filter::Favorites if !favorite => continue,
                Filter::Recent if recent.is_none() => continue,
                Filter::Provider(provider) if *provider != choice.key.provider => continue,
                _ => {}
            }
            let priority = if needle.is_empty() || choice.name == needle || choice.id == needle {
                0
            } else if choice.name.starts_with(&needle) || choice.id.starts_with(&needle) {
                1
            } else {
                2
            };
            let rank = match filter {
                Filter::All if choice.key.matches(current) => 0,
                Filter::All if favorite => 1,
                Filter::Recent | Filter::All => 2 + recent.unwrap_or(RECENT),
                _ => 0,
            };
            entries.push((priority, rank, idx));
        }
        entries.sort_unstable();
        entries.into_iter().map(|(_, _, idx)| idx).collect()
    }
}

fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[derive(Clone)]
pub struct Choice {
    pub key: ModelKey,
    pub(crate) account_binding: Option<String>,
    local_default_guard: bool,
    pub provider_name: String,
    pub label: String,
    pub efforts: Vec<String>,
    pub default_effort: String,
    pub toggle: bool,
    pub default_enabled: Option<bool>,
    pub managed: Option<&'static str>,
    pub disabled_reason: Option<String>,
    pub detail: String,
    pub context_length: Option<u64>,
    pub vision: Option<bool>,
    name: String,
    id: String,
    words: String,
}

pub fn catalog(frame: &Value) -> Vec<Choice> {
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    for provider in frame["providers"].as_array().into_iter().flatten() {
        let Some(source) = provider["id"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(mode @ ("cloud" | "local")) = provider["mode"].as_str() else {
            continue;
        };
        // Older hosts can still advertise accounts registered to other clients.
        // Keep their disconnect controls in Accounts, never offer them for chat.
        if matches!(
            source,
            "google-antigravity-native"
                | "opencode-go-workspace"
                | "openai-codex"
                | "minimax-oauth"
                | "minimax-oauth-cn"
        ) {
            continue;
        }
        let scoped =
            source == "chatgpt" || (source == "xai" && provider.get("account_binding").is_some());
        if scoped
            && (mode != "cloud"
                || provider["configured"] != true
                || frame["providers"]
                    .as_array()
                    .is_none_or(|groups| groups.iter().filter(|g| g["id"] == source).count() != 1))
        {
            continue;
        }
        let binding = if scoped {
            let Some(key) = provider["account_binding"].as_str().filter(|key| {
                key.len() == 64
                    && key
                        .bytes()
                        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
            }) else {
                continue;
            };
            Some(key)
        } else {
            None
        };
        let provider_name = match source {
            "chatgpt" => "ChatGPT plan",
            "openai" => "OpenAI API",
            "xai" => "xAI API",
            "gemini" => "Gemini API",
            _ => provider["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(source),
        };
        let terms = format!("{} {}", normalize(provider_name), normalize(source));
        for model in provider["models"].as_array().into_iter().flatten() {
            let Some(value) = model["id"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            let key = ModelKey {
                mode: mode.into(),
                provider: source.into(),
                model: value.into(),
            };
            if !seen.insert(key.clone()) {
                continue;
            }
            let label = model["label"]
                .as_str()
                .filter(|s| !matches!(source, "hermes" | "lmstudio") && !s.is_empty())
                .unwrap_or(value);
            let name = normalize(label);
            let id = normalize(value);
            let detail = model["detail"].as_str().unwrap_or("");
            let mut efforts = Vec::new();
            for level in model["reasoning_efforts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if !level.is_empty() && !efforts.iter().any(|e| e == level) {
                    efforts.push(level.to_owned());
                }
            }
            let mandatory = model["reasoning_mandatory"] == true;
            let toggle = efforts.is_empty() && !mandatory && model["reasoning_toggle"] == true;
            let managed = if !efforts.is_empty() || toggle {
                None
            } else if mandatory {
                Some("Always on")
            } else if model["reasoning_supported"] == true {
                Some("Managed")
            } else {
                None
            };
            let disabled_reason = (model["selectable"] == false || provider["configured"] == false)
                .then(|| {
                    model["disabled_reason"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(if detail.is_empty() {
                            "Unavailable"
                        } else {
                            detail
                        })
                        .to_owned()
                });
            entries.push(Choice {
                key,
                account_binding: binding.map(str::to_owned),
                local_default_guard: mode == "local" && frame["local_default_guard"] == true,
                provider_name: provider_name.into(),
                label: label.into(),
                detail: detail.into(),
                context_length: model["context_length"]
                    .as_u64()
                    .filter(|n| (1..=i32::MAX as u64).contains(n)),
                vision: model["vision"].as_bool(),
                default_effort: model["default_reasoning_effort"]
                    .as_str()
                    .unwrap_or("")
                    .into(),
                default_enabled: model["reasoning_default_enabled"].as_bool(),
                efforts,
                toggle,
                managed,
                disabled_reason,
                words: format!("{name} {id} {terms}"),
                name,
                id,
            });
        }
    }
    entries
}

#[derive(PartialEq)]
pub enum Pick {
    Session,
    Effort(String),
    Toggle(bool),
    Default,
}

pub struct Change {
    pub owner: String,
    pub operation: &'static str,
    pub request: String,
    pub sent: Instant,
    pub target: ModelKey,
    pub future: bool,
}

impl Change {
    pub fn expired(&self, now: Instant) -> bool {
        let limit = if self.future {
            Duration::from_secs(15)
        } else {
            let preparation = Duration::from_secs(120);
            let activation = if self.target.mode == "local" {
                Duration::from_secs(180)
            } else {
                Duration::ZERO
            };
            preparation + activation + Duration::from_secs(30)
        };
        now.duration_since(self.sent) >= limit
    }
}

impl Choice {
    pub(crate) fn access(&self) -> Option<&'static str> {
        match self.key.provider.as_str() {
            "chatgpt" => Some("ChatGPT plan"),
            "opencode-go" => Some("Go workspace key"),
            "minimax" | "minimax-cn" => Some("M Plan or API key"),
            "openai" | "xai" | "gemini" | "anthropic" | "opencode-zen" => Some("API key"),
            "local" if self.key.mode == "local" => Some("Local"),
            _ => None,
        }
    }

    pub fn unavailable(&self, future: bool, local: &str) -> Option<&str> {
        if future && self.account_binding.is_some() {
            Some("Available for individual chats only")
        } else if future && self.key.mode == "local" && self.key.model != local {
            Some("Load this local model first")
        } else {
            self.disabled_reason.as_deref()
        }
    }

    pub fn request(&self, owner: &str, pick: Pick, local: &str) -> Option<(Change, Value)> {
        let future = pick == Pick::Default;
        if owner.is_empty() || self.unavailable(future, local).is_some() {
            return None;
        }
        let request = Uuid::new_v4().to_string();
        let mut cmd = json!({"type":"mode:set","scope":if future {"default"}else{"session"},
            "mode":self.key.mode,"request_id":request});
        if !future {
            cmd["id"] = json!(owner);
            if let Some(binding) = &self.account_binding {
                cmd["expected_account_binding"] = json!(binding);
            }
        }
        if !future || self.key.mode == "cloud" {
            cmd["provider"] = json!(self.key.provider);
            cmd["model"] = json!(self.key.model);
        } else if self.local_default_guard {
            cmd["expected_local_model"] = json!(self.key.model);
        }
        match pick {
            Pick::Effort(level) if self.efforts.contains(&level) => {
                cmd["reasoning_effort"] = json!(level)
            }
            Pick::Toggle(enabled) if self.toggle => cmd["reasoning_enabled"] = json!(enabled),
            Pick::Session | Pick::Default => {}
            _ => return None,
        }
        Some((
            Change {
                owner: owner.into(),
                operation: "mode:set",
                request,
                sent: Instant::now(),
                target: self.key.clone(),
                future,
            },
            cmd,
        ))
    }
}

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;

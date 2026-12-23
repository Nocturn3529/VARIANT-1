use super::{hermes, lmstudio, ollama, ChatProfile, DiscoveredModels, Endpoint, ResponseError};
use reqwest::{
    header::{HeaderValue, ACCEPT, AUTHORIZATION},
    Client,
};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::time::Duration;
use zeroize::Zeroizing;

#[cfg(test)]
pub(super) mod fixture;

pub(super) fn origin<'a>(base: &'a str, expected: &str) -> Option<&'a str> {
    #[cfg(not(test))]
    if base != expected {
        return None;
    }
    let url = base.strip_suffix("/v1")?;
    #[cfg(test)]
    {
        let raw = url.strip_prefix("http://127.0.0.1:")?;
        let port = raw.parse::<u16>().ok()?;
        if matches!(port, 0 | 11434 | 8645 | 1234) || base == expected || raw != port.to_string() {
            return None;
        }
    }
    Some(url)
}

pub(super) async fn get<T: DeserializeOwned>(
    client: &Client,
    url: String,
    timeout: u64,
    limit: usize,
) -> Result<T, u16> {
    get_authorized(client, url, timeout, limit, None).await
}

pub(super) async fn get_authorized<T: DeserializeOwned>(
    client: &Client,
    url: String,
    timeout: u64,
    limit: usize,
    bearer: Option<&HeaderValue>,
) -> Result<T, u16> {
    let mut request = client.get(&url).header(ACCEPT, "application/json");
    if let Some(key) = bearer {
        let base = url.strip_suffix("/models").ok_or(0u16)?;
        if !key.is_sensitive() || origin(base, lmstudio::BASE).is_none() {
            return Err(0);
        }
        request = request.header(AUTHORIZATION, key.clone());
    }
    let mut response = request
        .timeout(Duration::from_secs(timeout))
        .send()
        .await
        .map_err(|_| 0u16)?;
    let status = response.status().as_u16();
    if status != 200
        || (bearer.is_some() && !super::attachment::reusable(&response, limit))
        || response.url().as_str() != url
        || response.content_length().is_some_and(|n| n > limit as u64)
    {
        return Err(status);
    }
    let mut bytes = Zeroizing::new(Vec::new());
    while let Some(chunk) = response.chunk().await.map_err(|_| status)? {
        if chunk.len() > limit - bytes.len() {
            return Err(status);
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.trim_ascii_start().first() != Some(&b'{') {
        return Err(status);
    }
    serde_json::from_slice(&bytes).map_err(|_| status)
}

const LEVELS: [&str; 8] = [
    "off", "none", "minimal", "low", "medium", "high", "xhigh", "max",
];

pub(super) fn detail(provider: &str, name: &str, row: &Value) -> Value {
    let mut out = json!({"id":name});
    if let Some(limit) = super::discovery::context_length(row) {
        out["context_length"] = json!(limit);
    }
    if provider != super::hermes::PROVIDER {
        return out;
    }
    if let Some(fields) = row["supported_parameters"].as_array() {
        if let Some(field) = ["reasoning", "reasoning_effort"]
            .into_iter()
            .find(|f| fields.iter().any(|x| x == *f))
        {
            out["supported_parameters"] = json!([field]);
        }
    }
    let rules = &row["reasoning"];
    let mut options = json!({});
    for key in ["mandatory", "default_enabled"] {
        if let Some(flag) = rules[key].as_bool() {
            options[key] = json!(flag);
        }
    }
    if let Some(level) = rules["default_effort"]
        .as_str()
        .filter(|v| LEVELS.contains(v))
    {
        options["default_effort"] = json!(level);
    }
    if let Some(levels) = rules["supported_efforts"].as_array() {
        let mut supported = Vec::new();
        for level in levels.iter().filter_map(Value::as_str) {
            if LEVELS.contains(&level) && !supported.contains(&level) {
                supported.push(level);
            }
        }
        options["supported_efforts"] = json!(supported);
    }
    if options != json!({}) {
        out["reasoning"] = options;
    }
    out
}

pub(super) struct Contract {
    pub(super) row: Value,
    levels: Vec<&'static str>,
    default: Option<&'static str>,
    nested: bool,
    pub(super) mandatory: Option<bool>,
}

impl Contract {
    fn new(row: Value) -> Self {
        let info = &row["reasoning"];
        let mandatory = info["mandatory"].as_bool();
        let parameter = row["supported_parameters"][0].as_str();
        let nested = parameter == Some("reasoning");
        let levels: Vec<_> = LEVELS
            .into_iter()
            .filter(|_| parameter.is_some())
            .filter(|&level| {
                info["supported_efforts"]
                    .as_array()
                    .is_some_and(|choices| choices.iter().any(|choice| choice == level))
            })
            .filter(|&level| mandatory != Some(true) || !matches!(level, "off" | "none"))
            .collect();
        let default = if mandatory == Some(false) && info["default_enabled"] == false {
            ["none", "off"]
                .into_iter()
                .find(|level| levels.contains(level))
        } else {
            levels
                .iter()
                .copied()
                .find(|&level| info["default_effort"] == level)
        };
        Self {
            row,
            levels,
            default,
            nested,
            mandatory,
        }
    }

    pub(super) fn policy(&self) -> super::efforts::Efforts<'_> {
        super::efforts::Efforts {
            levels: &self.levels,
            default: self.default,
            toggle: self.nested && self.mandatory == Some(false) && self.levels.is_empty(),
            default_enabled: self.row["reasoning"]["default_enabled"].as_bool(),
            known: self.nested || !self.levels.is_empty() || self.mandatory == Some(true),
        }
    }

    pub(super) fn project(&self, payload: &mut Value, profile: &ChatProfile, minimum: bool) {
        let level = if minimum {
            self.levels.first().copied()
        } else {
            profile.effort.as_deref().or(self.default)
        };
        if let Some(level) = level {
            if !self.nested {
                payload["reasoning_effort"] = json!(level);
            } else if matches!(level, "off" | "none") {
                payload["reasoning"] = json!({"enabled":false});
            } else {
                payload["reasoning"] = json!({"enabled":true,"effort":level});
            }
        } else if self.policy().toggle {
            if let Some(enabled) = minimum.then_some(false).or(profile.enabled) {
                payload["reasoning"] = json!({"enabled":enabled});
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopProvider {
    Ollama,
    Hermes,
    LmStudio,
}

impl DesktopProvider {
    pub fn all() -> impl Iterator<Item = Self> {
        [Self::Ollama, Self::Hermes, Self::LmStudio].into_iter()
    }

    pub fn named(id: &str) -> Option<Self> {
        Self::all().find(|p| p.id() == id)
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Ollama => ollama::PROVIDER,
            Self::Hermes => hermes::PROVIDER,
            Self::LmStudio => lmstudio::PROVIDER,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Ollama => "Ollama Desktop Cloud",
            Self::Hermes => "Hermes Agent (Nous OAuth)",
            Self::LmStudio => "LM Studio",
        }
    }

    pub fn base(self) -> &'static str {
        match self {
            Self::Ollama => ollama::BASE,
            Self::Hermes => hermes::BASE,
            Self::LmStudio => lmstudio::BASE,
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            Self::Ollama => "gemma4:31b-cloud",
            Self::Hermes => "meituan/longcat-2.5:free",
            Self::LmStudio => "local-model",
        }
    }

    pub fn uses_key(self, cloud: &Value) -> bool {
        let id = self.id();
        !(cloud["keys"][id].is_null() || cloud["keys"][id] == "")
            || !(cloud["credential_pools"][id].is_null()
                || cloud["credential_pools"][id]
                    .as_array()
                    .is_some_and(Vec::is_empty))
    }

    pub fn enabled(self, cloud: &Value) -> bool {
        let id = self.id();
        let section = |field: &str| cloud[field].is_null() || cloud[field].is_object();
        if !cloud.is_object()
            || !["keys", "credential_pools", "oauth", "provider_options"]
                .into_iter()
                .all(section)
            || (self != Self::LmStudio && self.uses_key(cloud))
            || !(cloud["oauth"][id].is_null()
                || cloud["oauth"][id].as_object().is_some_and(|v| v.is_empty()))
        {
            return false;
        }
        let Some(options) = cloud["provider_options"].get(id) else {
            return true;
        };
        options.as_object().is_some_and(|row| {
            row.iter().all(|(k, v)| match k.as_str() {
                "base_url" => {
                    v == self.base()
                        || v.as_str().and_then(|s| s.strip_suffix('/')) == Some(self.base())
                }
                "enabled" | "discover_models" => v == true,
                "synthetic_auth" => v == false,
                "profile" => v.as_object().is_some_and(|p| p.is_empty()),
                "models" => v
                    .as_array()
                    .is_some_and(|items| items.len() <= super::catalog::MAX_MODELS),
                "context_windows" => v.is_object(),
                "context_window" | "context_window_tokens" => v.is_number() || v.is_string(),
                _ => false,
            })
        })
    }

    pub(super) fn valid(self, model: &str) -> bool {
        match self {
            Self::Ollama => ollama::valid(model),
            Self::Hermes => hermes::valid(model),
            Self::LmStudio => lmstudio::valid(model),
        }
    }

    pub(super) fn profile(
        self,
        model: &str,
        observed: &Value,
    ) -> Result<ChatProfile, ResponseError> {
        if !self.valid(model) || observed["id"] != model {
            return Err(ResponseError::Configuration);
        }
        let mut profile = ChatProfile::new(Endpoint::Cloud, self.base(), model, None)?;
        profile.builtin = Some(self.id());
        if self != Self::Ollama {
            profile.contract = Some(Contract::new(detail(self.id(), model, observed)).into());
        }
        Ok(profile)
    }

    pub(super) async fn discover(
        self,
        client: &Client,
        base: &str,
        bearer: Option<&HeaderValue>,
    ) -> DiscoveredModels {
        match self {
            Self::Ollama => ollama::discover(client, base).await,
            Self::Hermes => hermes::discover(client, base).await,
            Self::LmStudio => lmstudio::discover(client, base, bearer).await,
        }
    }

    pub(super) async fn require(
        self,
        client: &Client,
        base: &str,
        model: &str,
        contract: Option<&Contract>,
        bearer: Option<&HeaderValue>,
    ) -> Result<(), ResponseError> {
        match self {
            Self::Ollama => ollama::require(client, base, model).await,
            Self::Hermes | Self::LmStudio => {
                let expected = contract
                    .filter(|value| value.row["id"] == model)
                    .ok_or(ResponseError::Configuration)?;
                if self == Self::LmStudio {
                    lmstudio::require(client, base, &expected.row, bearer).await
                } else {
                    hermes::require(client, base, &expected.row).await
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "desktop_tests.rs"]
mod tests;

#[cfg(test)]
mod nous_tests;

use super::access::Grant;
use super::builtin::{codex_model, CODEX, CODEX_MODELS};
use super::catalog::{valid_name, MAX_MODELS};
use super::{ChatProfile, DesktopProvider, Endpoint, ResponseError};
use crate::credentials::subscription::{
    google as google_ai, workspace_listing, WORKSPACE, WORKSPACE_LIST,
};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use reqwest::Client;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::time::Duration;
use variant1_kernel_supervisor::bridge::parse_payload;
use zeroize::Zeroizing;

#[cfg(test)]
mod google;
#[cfg(test)]
mod reconnect;
#[cfg(test)]
mod tests;

const BODY_LIMIT: usize = 2 * 1024 * 1024;
const LEVELS: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

pub struct Discovery {
    target: String,
    headers: HeaderMap,
    endpoint: Endpoint,
    builtin: Option<&'static str>,
    pub(super) grant: Option<Grant>,
}

pub struct DiscoveredModels {
    pub models: Option<Vec<String>>,
    pub details: Vec<Value>,
    pub status: u16,
}

pub(super) fn context_length(row: &Value) -> Option<u64> {
    ["context_length", "context_window", "inputTokenLimit"]
        .into_iter()
        .find_map(|key| {
            row[key]
                .as_u64()
                .filter(|n| (1..=2_147_483_647).contains(n))
        })
}

fn reasoning(row: &Value) -> Option<Value> {
    let raw = &row["reasoning"];
    if !raw.is_object() {
        return row["supported_parameters"]
            .as_array()?
            .iter()
            .take(128)
            .any(|v| v == "reasoning")
            .then(|| json!({}));
    }
    let mut options = json!({});
    for key in ["mandatory", "default_enabled"] {
        if let Some(value) = raw.get(key) {
            options[key] = json!(value.as_bool()?);
        }
    }
    if let Some(level) = raw["default_effort"]
        .as_str()
        .filter(|level| LEVELS.contains(level))
    {
        options["default_effort"] = json!(level);
    }
    match raw.get("supported_efforts") {
        None => (),
        Some(Value::Null) => options["supported_efforts"] = Value::Null,
        Some(Value::Array(levels)) if levels.len() <= 64 => {
            let supported: Vec<_> = LEVELS
                .iter()
                .copied()
                .filter(|level| levels.iter().any(|value| value == *level))
                .collect();
            if !levels.is_empty() && supported.is_empty() {
                return None;
            }
            options["supported_efforts"] = json!(supported);
        }
        _ => return None,
    }
    Some(options)
}

pub(super) fn detail(provider: &str, name: &str, row: &Value) -> Value {
    if provider == super::hermes::PROVIDER {
        return super::desktop::detail(provider, name, row);
    }
    let mut detail = json!({"id":name});
    if provider == CODEX {
        return detail;
    }
    if let Some(limit) = context_length(row) {
        detail["context_length"] = json!(limit);
    } else if provider == "opencode-go" {
        if let Some(limit) = row["limit"]["context"]
            .as_u64()
            .filter(|n| (1..=2_147_483_647).contains(n))
        {
            detail["context_length"] = json!(limit);
        }
    }
    if provider == "openrouter" {
        if let Some(options) = reasoning(row) {
            detail["reasoning"] = options;
        }
    }
    detail
}

impl Discovery {
    pub fn desktop(settings: &Value, provider: DesktopProvider) -> Result<Self, ResponseError> {
        if !provider.enabled(&settings["cloud"]) || provider.uses_key(&settings["cloud"]) {
            return Err(ResponseError::Configuration);
        }
        Ok(Self {
            target: provider.base().to_owned(),
            headers: HeaderMap::new(),
            endpoint: Endpoint::Cloud,
            builtin: Some(provider.id()),
            grant: None,
        })
    }

    pub(super) fn keyed_desktop(grant: Grant, header: HeaderValue) -> Self {
        let mut headers = HeaderMap::new();
        headers.insert(reqwest::header::AUTHORIZATION, header);
        Self {
            target: super::lmstudio::BASE.to_owned(),
            headers,
            endpoint: Endpoint::Cloud,
            builtin: Some(super::lmstudio::PROVIDER),
            grant: Some(grant),
        }
    }

    pub(super) fn target(profile: &ChatProfile) -> String {
        let base = profile.base_url();
        if profile.builtin == Some("opencode-go") && !profile.is_loopback() {
            return format!("{base}/v1/models");
        }
        if profile.builtin == Some(google_ai::PROVIDER) {
            return google_ai::LIST.to_owned();
        }
        if profile.builtin == Some(WORKSPACE) {
            return WORKSPACE_LIST.to_owned();
        }
        if profile.builtin == Some(CODEX) {
            return CODEX_MODELS.to_owned();
        }
        if profile.builtin.is_some() {
            if profile.endpoint() == Endpoint::Gemini {
                return format!("{base}/models?pageSize=100");
            }
            let version =
                if !base.ends_with("/v1") && profile.url().starts_with(&format!("{base}/v1/")) {
                    "/v1"
                } else {
                    ""
                };
            let query = if profile.builtin == Some("nebius-token-factory") {
                "?verbose=true"
            } else {
                ""
            };
            return format!("{base}{version}/models{query}");
        }
        format!("{base}/models")
    }

    /// A user-reviewed, one-off GET for a draft server without account access.
    pub fn anonymous_preview(profile: ChatProfile) -> Result<Self, ResponseError> {
        if (!profile.is_loopback() && !profile.base_url().starts_with("https://"))
            || profile.grant.is_some()
            || profile.builtin.is_some()
        {
            return Err(ResponseError::Configuration);
        }
        let mut probe = Self::new(profile, None)?;
        probe.headers.clear();
        probe
            .headers
            .insert(ACCEPT, HeaderValue::from_static("application/json"));
        Ok(probe)
    }

    pub fn loopback(profile: ChatProfile, key: Option<&str>) -> Result<Self, ResponseError> {
        if !profile.is_loopback() || profile.grant.is_some() || profile.builtin.is_some() {
            return Err(ResponseError::Configuration);
        }
        Self::new(profile, key)
    }

    pub(super) fn new(profile: ChatProfile, key: Option<&str>) -> Result<Self, ResponseError> {
        if profile.endpoint() == Endpoint::Local {
            return Err(ResponseError::Configuration);
        }
        let profile = match key {
            Some(token) => profile.with_api_key(token)?,
            None => profile,
        };
        let target = Self::target(&profile);
        let endpoint = profile.endpoint();
        let google = profile.builtin == Some(google_ai::PROVIDER);
        if google
            && (profile.base_url() != google_ai::BASE
                || profile.url() != google_ai::STREAM
                || profile.grant.is_some()
                || profile.headers.len() != 3)
        {
            return Err(ResponseError::Configuration);
        }
        let mut headers = profile.headers;
        if profile.builtin == Some(WORKSPACE) {
            headers.remove("anthropic-version");
        }
        if !google && profile.builtin != Some(CODEX) {
            headers.remove(CONTENT_TYPE);
        }
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let request = Self {
            target,
            headers,
            endpoint,
            builtin: profile.builtin,
            grant: None,
        };
        if google && request.google_bearer().is_none() {
            return Err(ResponseError::Configuration);
        }
        Ok(request)
    }

    fn google_bearer(&self) -> Option<&str> {
        if self.builtin != Some(google_ai::PROVIDER)
            || self.endpoint != Endpoint::Gemini
            || self.target != google_ai::LIST
            || self.headers.len() != 4
            || self.headers.get(CONTENT_TYPE)? != "application/json"
            || self.headers.get(ACCEPT)? != "application/json"
            || self.headers.get(USER_AGENT)? != google_ai::AGENT
        {
            return None;
        }
        let auth = self.headers.get(AUTHORIZATION)?;
        let token = auth.to_str().ok()?.strip_prefix("Bearer ")?;
        (auth.is_sensitive()
            && (1..=32 * 1024).contains(&token.len())
            && token.bytes().all(|b| b.is_ascii_graphic()))
        .then_some(token)
    }

    fn request(&self, client: &Client) -> Option<reqwest::RequestBuilder> {
        let request = if self.builtin == Some(google_ai::PROVIDER) {
            self.google_bearer()?;
            client.post(google_ai::LIST).body("{}")
        } else {
            client.get(&self.target)
        };
        Some(request.headers(self.headers.clone()))
    }

    fn row_id<'a>(&self, row: &'a Value) -> Option<&'a str> {
        let gemini = self.endpoint == Endpoint::Gemini;
        let native_gemini =
            gemini && (self.builtin.is_some() || row.get("supportedGenerationMethods").is_some());
        let raw = if self.builtin == Some(CODEX) {
            if let Some(value) = row.get("visibility").filter(|v| !v.is_null()) {
                let visibility = value.as_str()?.trim();
                if visibility.eq_ignore_ascii_case("hide")
                    || visibility.eq_ignore_ascii_case("hidden")
                {
                    return None;
                }
            }
            ["slug", "id", "model"]
                .into_iter()
                .find_map(|key| row[key].as_str().filter(|text| !text.is_empty()))?
        } else if native_gemini {
            if !row["supportedGenerationMethods"]
                .as_array()?
                .iter()
                .any(|method| method == "generateContent" || method == "streamGenerateContent")
            {
                return None;
            }
            row["name"].as_str()?
        } else if self.builtin.is_some() {
            row["id"].as_str()?
        } else {
            row.as_str()
                .or_else(|| row["id"].as_str().filter(|id| !id.trim().is_empty()))
                .or_else(|| row["name"].as_str())?
        };
        let name = raw.trim();
        let name = if gemini {
            name.strip_prefix("models/").unwrap_or(name)
        } else {
            name
        };
        if !valid_name(name)
            || (self.builtin == Some(CODEX) && !codex_model(name))
            || raw.chars().any(char::is_control)
            || (native_gemini
                && !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
            || self
                .headers
                .values()
                .filter(|value| value.is_sensitive())
                .any(|value| {
                    std::str::from_utf8(value.as_bytes())
                        .ok()
                        .is_none_or(|secret| {
                            name.contains(secret.strip_prefix("Bearer ").unwrap_or(secret).trim())
                        })
                })
        {
            return None;
        }
        Some(name)
    }

    fn details(&self, data: &[u8]) -> Option<Vec<Value>> {
        if self.builtin == Some(crate::credentials::subscription::CHATGPT) {
            let access = self
                .headers
                .get(AUTHORIZATION)?
                .to_str()
                .ok()?
                .strip_prefix("Bearer ")?;
            let rows = super::chatgpt::listing(data)?;
            return (!access.is_empty()
                && rows.iter().all(|r| {
                    ["id", "label"]
                        .iter()
                        .all(|&key| r[key].as_str().is_some_and(|s| !s.contains(access)))
                }))
            .then_some(rows);
        }
        if matches!(self.builtin, Some(WORKSPACE | google_ai::PROVIDER)) {
            let (bearer, rows) = if self.builtin == Some(google_ai::PROVIDER) {
                (self.google_bearer()?, google_ai::listing(data)?)
            } else {
                let bearer = self
                    .headers
                    .get(AUTHORIZATION)?
                    .to_str()
                    .ok()?
                    .strip_prefix("Bearer ")?;
                (bearer, workspace_listing(data)?)
            };
            return (!bearer.is_empty()
                && rows
                    .iter()
                    .all(|r| r["id"].as_str().is_some_and(|name| !name.contains(bearer))))
            .then_some(rows);
        }
        let payload = parse_payload(data).ok()?;
        let rows = if self.builtin == Some(CODEX) {
            payload["models"]
                .as_array()
                .or_else(|| payload["data"].as_array())?
        } else if self.builtin.is_some() {
            payload[if self.endpoint == Endpoint::Gemini {
                "models"
            } else {
                "data"
            }]
            .as_array()?
        } else {
            payload
                .as_array()
                .or_else(|| payload["data"].as_array())
                .or_else(|| payload["models"].as_array())?
        };
        let mut seen = HashSet::new();
        let mut details = Vec::new();
        for row in rows {
            // Go also lists embeddings, speech and decisions on this endpoint.
            // No provider-supplied URL or API descriptor controls dispatch.
            if self.builtin == Some("opencode-go")
                && self.target.starts_with("https://opencode.ai/")
                && (row["type"] != "chat" || !row["id"].as_str().is_some_and(super::chatgpt::slug))
            {
                continue;
            }
            if let Some(id) = self.row_id(row).filter(|id| seen.insert(*id)) {
                details.push(detail(self.builtin.unwrap_or_default(), id, row));
                if details.len() == MAX_MODELS {
                    break;
                }
            }
        }
        (rows.is_empty() || !details.is_empty()).then_some(details)
    }

    pub async fn fetch(self) -> DiscoveredModels {
        self.fetch_reviewed().await.0
    }

    pub async fn fetch_reviewed(self) -> (DiscoveredModels, Option<super::DesktopSession>) {
        let mut session = None;
        let result = self.fetch_inner(&mut session).await;
        (result, session)
    }

    async fn fetch_inner(self, session: &mut Option<super::DesktopSession>) -> DiscoveredModels {
        let mut result = DiscoveredModels {
            models: None,
            details: Vec::new(),
            status: 0,
        };
        let plan = self.builtin == Some(crate::credentials::subscription::CHATGPT);
        if self.grant.as_ref().is_some_and(Grant::legacy_subscription)
            || (plan
                && (self.target != super::chatgpt::MODELS
                    || self.endpoint != Endpoint::Responses
                    || self
                        .grant
                        .as_ref()
                        .and_then(|g| g.principal.as_deref())
                        .is_none_or(str::is_empty)
                    || self.headers.len() != 3
                    || self
                        .headers
                        .get(USER_AGENT)
                        .is_none_or(|h| h != "VARIANT-1")
                    || self
                        .headers
                        .get(ACCEPT)
                        .is_none_or(|h| h != "application/json")
                    || self
                        .headers
                        .get(AUTHORIZATION)
                        .is_none_or(|h| !h.is_sensitive())))
        {
            return result;
        }
        let google = self.builtin == Some(google_ai::PROVIDER);
        if google
            && self
                .grant
                .as_ref()
                .and_then(|grant| grant.principal.as_deref())
                .is_none_or(str::is_empty)
        {
            return result;
        }
        if self
            .grant
            .as_ref()
            .is_some_and(|grant| !grant.consume_discovery())
        {
            return result;
        }
        if let Some(helper) = self.builtin.and_then(DesktopProvider::named) {
            let bearer = self.headers.get(reqwest::header::AUTHORIZATION);
            if self.endpoint != Endpoint::Cloud
                || self.headers.len() != usize::from(bearer.is_some())
                || self.grant.is_some() != bearer.is_some()
                || (bearer.is_some() && helper != DesktopProvider::LmStudio)
            {
                return result;
            }
            let connection = super::attachment::SingleConnection::new();
            let Ok(client) = connection.client() else {
                return result;
            };
            let checked = helper.discover(&client, &self.target, bearer).await;
            if let Some(grant) = &self.grant {
                if checked
                    .models
                    .as_ref()
                    .is_some_and(|items| !items.is_empty())
                {
                    *session = super::DesktopSession::verified(
                        grant,
                        &self.target,
                        &checked.details,
                        connection,
                        client,
                    );
                    if session.is_none() {
                        return result;
                    }
                }
            }
            return checked;
        }
        let Ok(client) = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(20))
            .connect_timeout(Duration::from_secs(8))
            .build()
        else {
            return result;
        };
        let Some(request) = self.request(&client) else {
            return result;
        };
        let Ok(mut response) = request.send().await else {
            return result;
        };
        let current = || !(google || plan) || self.grant.as_ref().is_some_and(Grant::current);
        if !current() {
            return result;
        }
        result.status = response.status().as_u16();
        if !response.status().is_success()
            || ((google || plan || self.builtin == Some(CODEX)) && result.status != 200)
            || response
                .content_length()
                .is_some_and(|n| n > BODY_LIMIT as u64)
        {
            return result;
        }
        let mut body = Zeroizing::new(Vec::new());
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) if chunk.len() <= BODY_LIMIT - body.len() => {
                    body.extend_from_slice(&chunk)
                }
                Ok(None) => {
                    if let Some(details) = self.details(&body) {
                        if !current() {
                            result.status = 0;
                            return result;
                        }
                        result.models = Some(
                            details
                                .iter()
                                .filter_map(|row| row["id"].as_str().map(str::to_owned))
                                .collect(),
                        );
                        result.details = details;
                    }
                    return result;
                }
                _ => return result,
            }
        }
    }
}

#[cfg(test)]
mod lmstudio;

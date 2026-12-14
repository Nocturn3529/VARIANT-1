use super::{ChatProfile, Endpoint, ResponseError};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, CONTENT_TYPE};
use reqwest::Client;
use serde_json::Value;
use std::collections::HashSet;
use std::time::Duration;
use zeroize::Zeroizing;

const BODY_LIMIT: usize = 2 * 1024 * 1024;

pub struct Discovery {
    target: String,
    headers: HeaderMap,
    endpoint: Endpoint,
    builtin: bool,
}

pub struct DiscoveredModels {
    pub models: Option<Vec<String>>,
    pub status: u16,
}

impl Discovery {
    pub(super) fn target(profile: &ChatProfile) -> String {
        let base = profile.base_url();
        if profile.builtin.is_some() {
            if profile.endpoint() == Endpoint::Gemini {
                return format!("{base}/models?pageSize=100");
            }
            if !base.ends_with("/v1") && profile.url().starts_with(&format!("{base}/v1/")) {
                return format!("{base}/v1/models");
            }
            if profile.builtin == Some("nebius") && !profile.is_loopback() {
                return format!("{base}/models?verbose=true");
            }
        }
        format!("{base}/models")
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
        let mut headers = profile.headers;
        headers.remove(CONTENT_TYPE);
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        Ok(Self {
            target,
            headers,
            endpoint,
            builtin: profile.builtin.is_some(),
        })
    }

    fn names(&self, data: &[u8]) -> Option<Vec<String>> {
        let payload: Value = serde_json::from_slice(data).ok()?;
        let rows = if self.builtin {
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
        let secret = self
            .headers
            .values()
            .find(|v| v.is_sensitive())
            .and_then(|v| v.to_str().ok())
            .map(|s| s.strip_prefix("Bearer ").unwrap_or(s));
        let mut names = Vec::new();
        let mut seen = HashSet::new();
        for row in rows {
            if self.builtin
                && self.endpoint == Endpoint::Gemini
                && !row["supportedGenerationMethods"]
                    .as_array()
                    .is_some_and(|methods| {
                        methods.iter().any(|name| {
                            name == "generateContent" || name == "streamGenerateContent"
                        })
                    })
            {
                continue;
            }
            if self.builtin
                && self.endpoint != Endpoint::Gemini
                && !row["id"].as_str().is_some_and(|v| !v.trim().is_empty())
            {
                continue;
            }
            let Some(name) = row
                .as_str()
                .or_else(|| row["id"].as_str().filter(|v| !v.trim().is_empty()))
                .or_else(|| row["name"].as_str())
            else {
                continue;
            };
            let name = name.trim();
            let name = if self.endpoint == Endpoint::Gemini {
                name.strip_prefix("models/").unwrap_or(name)
            } else {
                name
            };
            if name.is_empty()
                || name.chars().count() > 300
                || name.chars().any(char::is_control)
                || secret.is_some_and(|s| name.contains(s))
                || !seen.insert(name)
            {
                continue;
            }
            names.push(name.to_owned());
            if names.len() == 500 {
                break;
            }
        }
        (rows.is_empty() || !names.is_empty()).then_some(names)
    }

    pub async fn fetch(self) -> DiscoveredModels {
        let mut result = DiscoveredModels {
            models: None,
            status: 0,
        };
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
        let Ok(mut response) = client
            .get(&self.target)
            .headers(self.headers.clone())
            .send()
            .await
        else {
            return result;
        };
        result.status = response.status().as_u16();
        if !response.status().is_success()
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
                    result.models = self.names(&body);
                    return result;
                }
                _ => return result,
            }
        }
    }
}

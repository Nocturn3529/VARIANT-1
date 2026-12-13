use super::{read_chat_response, AssistantTurn, Endpoint, ModelEvent, ResponseError};
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use reqwest::{Client, Url};
use serde_json::Value;
use std::collections::HashSet;
use std::future::Future;
use std::time::Duration;
use tokio::sync::mpsc::Sender;

pub struct PreparedChatRequest {
    pub endpoint: Endpoint,
    pub url: String,
    pub headers: HeaderMap,
    pub payload: Value,
}

#[derive(Clone)]
pub struct ChatProfile {
    endpoint: Endpoint,
    url: String,
    model: String,
    headers: HeaderMap,
    llama_budget: Option<i64>,
    effort: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ChatOptions {
    pub max_tokens: u32,
    pub temperature: f64,
    pub top_p: f64,
    pub json_mode: bool,
    pub ipython: bool,
    pub reasoning_budget: Option<i64>,
}

impl Default for ChatOptions {
    fn default() -> Self {
        Self {
            max_tokens: 512,
            temperature: 0.7,
            top_p: 0.95,
            json_mode: false,
            ipython: false,
            reasoning_budget: None,
        }
    }
}

fn parse_url(value: &str, query: Option<&str>) -> Result<Url, ResponseError> {
    let url = Url::parse(value).map_err(|_| ResponseError::Configuration)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query() != query
        || url.fragment().is_some()
    {
        return Err(ResponseError::Configuration);
    }
    Ok(url)
}

fn request_url(value: &str, endpoint: Endpoint) -> Result<Url, ResponseError> {
    parse_url(value, (endpoint == Endpoint::Gemini).then_some("alt=sse"))
}

impl PreparedChatRequest {
    fn gemini_ids(&self) -> HashSet<String> {
        self.payload["contents"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| row["role"] == "model")
            .filter_map(|row| row["parts"].as_array())
            .flatten()
            .filter_map(|part| part["functionCall"]["id"].as_str().map(str::to_owned))
            .collect()
    }

    fn requests_ipython(&self) -> Result<bool, ResponseError> {
        let valid = match self.endpoint {
            Endpoint::Gemini => {
                self.payload["contents"].is_array() && self.payload["generationConfig"].is_object()
            }
            _ => self.payload["stream"] == true && self.payload["messages"].is_array(),
        };
        if !valid {
            return Err(ResponseError::Configuration);
        }
        let Some(tools) = self.payload.get("tools") else {
            return Ok(false);
        };
        let [tool] = tools
            .as_array()
            .ok_or(ResponseError::Configuration)?
            .as_slice()
        else {
            return Err(ResponseError::Configuration);
        };
        let ipython = match self.endpoint {
            Endpoint::Anthropic => tool["name"] == "ipython",
            Endpoint::Gemini => {
                matches!(tool["functionDeclarations"].as_array().map(Vec::as_slice),Some([function]) if function["name"]=="ipython")
            }
            Endpoint::Cloud | Endpoint::Local => tool["function"]["name"] == "ipython",
        };
        if !ipython {
            return Err(ResponseError::Configuration);
        }
        Ok(true)
    }
}

fn literal_loopback(url: &Url) -> bool {
    url.host_str()
        .and_then(|host| {
            host.trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .ok()
        })
        .is_some_and(|address| address.is_loopback())
}

impl ChatProfile {
    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn is_loopback(&self) -> bool {
        request_url(&self.url, self.endpoint).is_ok_and(|url| literal_loopback(&url))
    }

    pub fn custom(config: &Value, provider: &str, model: &str) -> Result<Self, ResponseError> {
        if !provider.starts_with("custom-") || model.trim().is_empty() {
            return Err(ResponseError::Configuration);
        }
        let rows = config
            .pointer("/cloud/custom_endpoints")
            .and_then(Value::as_array)
            .ok_or(ResponseError::Configuration)?;
        let row = rows
            .iter()
            .take(64)
            .find(|row| row["id"] == provider)
            .ok_or(ResponseError::Configuration)?;
        if row["model"] != model
            && !row["models"]
                .as_array()
                .is_some_and(|models| models.iter().take(500).any(|entry| entry == model))
        {
            return Err(ResponseError::Configuration);
        }
        let base = row["base_url"]
            .as_str()
            .ok_or(ResponseError::Configuration)?;
        Self::new(Endpoint::Cloud, base, model, None)
    }

    pub fn anthropic(base_url: &str, model: &str) -> Result<Self, ResponseError> {
        Self::new(Endpoint::Anthropic, base_url, model, None)
    }

    pub fn gemini(base_url: &str, model: &str) -> Result<Self, ResponseError> {
        Self::new(Endpoint::Gemini, base_url, model, None)
    }

    pub fn endpoint(&self) -> Endpoint {
        self.endpoint
    }

    pub fn reasoning_efforts(&self) -> &'static [&'static str] {
        super::profiles::efforts(self.endpoint, &self.model).levels
    }

    pub fn default_reasoning_effort(&self) -> Option<&'static str> {
        super::profiles::efforts(self.endpoint, &self.model).default
    }

    pub fn with_reasoning_effort(mut self, effort: &str) -> Result<Self, ResponseError> {
        if !self.reasoning_efforts().contains(&effort) {
            return Err(ResponseError::Configuration);
        }
        self.effort = Some(effort.to_owned());
        Ok(self)
    }

    pub fn local(
        base_url: &str,
        model: &str,
        llama_budget: Option<i64>,
    ) -> Result<Self, ResponseError> {
        Self::new(Endpoint::Local, base_url, model, llama_budget)
    }

    fn new(
        endpoint: Endpoint,
        base: &str,
        model: &str,
        llama_budget: Option<i64>,
    ) -> Result<Self, ResponseError> {
        let base = parse_url(base.trim(), None)?;
        let clean = base.as_str().trim_end_matches('/');
        let model = model.trim();
        if model.is_empty() && llama_budget.is_none() {
            return Err(ResponseError::Configuration);
        }
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let url = if endpoint == Endpoint::Gemini {
            if !model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            {
                return Err(ResponseError::Configuration);
            }
            format!("{clean}/models/{model}:streamGenerateContent?alt=sse")
        } else {
            let version = if clean.ends_with("/v1") { "" } else { "/v1" };
            let method = if endpoint == Endpoint::Anthropic {
                headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
                "messages"
            } else {
                "chat/completions"
            };
            format!("{clean}{version}/{method}")
        };
        Ok(Self {
            endpoint,
            url,
            model: model.to_owned(),
            headers,
            llama_budget,
            effort: None,
        })
    }

    pub fn with_api_key(mut self, credential: &str) -> Result<Self, ResponseError> {
        let header = match self.endpoint {
            Endpoint::Anthropic => "x-api-key",
            Endpoint::Gemini => "x-goog-api-key",
            _ => return self.with_bearer(credential),
        };
        if credential.trim().is_empty() || self.headers.contains_key(AUTHORIZATION) {
            return Err(ResponseError::Configuration);
        }
        let mut value =
            HeaderValue::from_str(credential).map_err(|_| ResponseError::Configuration)?;
        value.set_sensitive(true);
        self.headers.insert(header, value);
        Ok(self)
    }

    pub fn with_bearer(mut self, credential: &str) -> Result<Self, ResponseError> {
        if credential.trim().is_empty()
            || self.headers.contains_key("x-api-key")
            || self.headers.contains_key("x-goog-api-key")
        {
            return Err(ResponseError::Configuration);
        }
        let mut value = HeaderValue::from_str(&format!("Bearer {credential}"))
            .map_err(|_| ResponseError::Configuration)?;
        value.set_sensitive(true);
        self.headers.insert(AUTHORIZATION, value);
        Ok(self)
    }

    pub fn prepare(
        &self,
        messages: &[Value],
        options: &ChatOptions,
    ) -> Result<PreparedChatRequest, ResponseError> {
        if options.max_tokens == 0 || !options.temperature.is_finite() || !options.top_p.is_finite()
        {
            return Err(ResponseError::Configuration);
        }
        let payload = super::profiles::prepare(
            self.endpoint,
            &self.model,
            options,
            messages,
            self.llama_budget,
            self.effort.as_deref(),
        )?;
        Ok(PreparedChatRequest {
            endpoint: self.endpoint,
            url: self.url.clone(),
            headers: self.headers.clone(),
            payload,
        })
    }
}

#[derive(Clone)]
pub struct ChatClient {
    client: Client,
    loopback_only: bool,
}

impl ChatClient {
    pub fn loopback() -> Result<Self, ResponseError> {
        Ok(Self {
            loopback_only: true,
            ..Self::new()?
        })
    }

    pub fn new() -> Result<Self, ResponseError> {
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(180))
            .build()
            .map_err(|_| ResponseError::Configuration)?;
        Ok(Self {
            client,
            loopback_only: false,
        })
    }

    pub async fn stream(
        &self,
        request: PreparedChatRequest,
        events: Sender<ModelEvent>,
        cancelled: impl Future<Output = ()>,
    ) -> Result<AssistantTurn, ResponseError> {
        let url = request_url(&request.url, request.endpoint)?;
        if self.loopback_only && !literal_loopback(&url) {
            return Err(ResponseError::Configuration);
        }
        let tools = request.requests_ipython()?;
        let mut prior = request.gemini_ids();
        let send = self
            .client
            .post(url)
            .headers(request.headers)
            .json(&request.payload)
            .send();
        tokio::pin!(cancelled);
        let response = tokio::select! {
            biased;
            _ = &mut cancelled => return Err(ResponseError::Cancelled),
            _ = events.closed() => return Err(ResponseError::Cancelled),
            result = send => result.map_err(|_| ResponseError::Transport)?,
        };
        let mut result = read_chat_response(response, request.endpoint, events, cancelled).await?;
        if !tools && !result.tool_calls.is_empty() {
            return Err(ResponseError::UnsolicitedTools);
        }
        if request.endpoint == Endpoint::Gemini && !prior.is_empty() {
            for call in &result.tool_calls {
                if call.provider_replay["gemini"]["id"].is_string() {
                    prior.insert(call.id.clone());
                }
            }
            let mut next = 0;
            for call in &mut result.tool_calls {
                if !call.provider_replay["gemini"]["id"].is_string() {
                    while !prior.insert(call.id.clone()) {
                        next += 1;
                        call.id = format!("gemini_{next}");
                    }
                }
            }
        }
        Ok(result)
    }
}

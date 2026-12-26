mod google_ai;
use super::access::Grant;
use super::{response, AssistantTurn, DesktopProvider, Endpoint, ModelEvent, ResponseError};
use crate::credentials::subscription::google;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use reqwest::{Client, Url};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::future::Future;
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::mpsc::Sender;

#[cfg(test)]
mod chatgpt_tests;
#[cfg(test)]
pub(super) mod codex_tests;
#[cfg(test)]
mod plan_key_tests;
#[cfg(test)]
mod xai_tests;

pub struct PreparedChatRequest {
    pub endpoint: Endpoint,
    pub url: String,
    pub headers: HeaderMap,
    pub payload: Value,
    receipt: response::receipt::Receipt,
    destination: Destination,
    continuation: Option<super::messages::PendingReplay>,
}

struct Destination {
    google: Option<google_ai::GoogleRequest>,
    contract: Option<Arc<super::desktop::Contract>>,
    helper: Option<DesktopProvider>,
    endpoint: Endpoint,
    url: String,
    headers: HeaderMap,
    model: Option<Value>,
    payload_digest: Option<[u8; 32]>,
    grant: Option<Grant>,
}

#[derive(Clone)]
pub struct ChatProfile {
    pub(super) google_project: Option<Arc<zeroize::Zeroizing<String>>>,
    pub(super) google_chat: Option<String>,
    pub(super) contract: Option<Arc<super::desktop::Contract>>,
    pub(super) workspace_reasoning: Option<Arc<super::efforts::Workspace>>,
    pub(super) plan_summaries: bool,
    endpoint: Endpoint,
    pub(super) base_url: String,
    pub(super) builtin: Option<&'static str>,
    pub(super) enabled: Option<bool>,
    pub(super) local_adapter: &'static str,
    pub(super) url: String,
    model: String,
    pub(super) headers: HeaderMap,
    pub(super) llama_budget: Option<i64>,
    pub(super) effort: Option<String>,
    pub(super) grant: Option<Grant>,
    pub(super) egress: Option<Arc<super::outbound::Guard>>,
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
    fn payload_digest(payload: &Value) -> Result<[u8; 32], ResponseError> {
        let mut digest = Sha256::new();
        serde_json::to_writer(&mut digest, payload).map_err(|_| ResponseError::Configuration)?;
        Ok(digest.finalize().into())
    }

    pub fn response_receipt(&self) -> tokio::sync::watch::Receiver<Value> {
        self.receipt.subscribe()
    }

    fn validated_url(&self, identity: Option<&Weak<()>>) -> Result<Url, ResponseError> {
        if self.url != self.destination.url
            || self.endpoint != self.destination.endpoint
            || self.headers != self.destination.headers
            || self.payload.get("model") != self.destination.model.as_ref()
            || self
                .destination
                .payload_digest
                .is_some_and(|stamp| Self::payload_digest(&self.payload).ok() != Some(stamp))
        {
            return Err(ResponseError::Configuration);
        }
        let url = request_url(&self.url, self.endpoint)?;
        match &self.destination.grant {
            Some(grant)
                if (literal_loopback(&url) || url.scheme() == "https")
                    && grant.consume(identity) =>
            {
                Ok(url)
            }
            None if literal_loopback(&url) => Ok(url),
            _ => Err(ResponseError::Configuration),
        }
    }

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
            Endpoint::Responses => {
                self.payload["stream"] == true && self.payload["input"].is_array()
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
            Endpoint::Anthropic | Endpoint::Responses => tool["name"] == "ipython",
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
    pub fn needs_credential(&self) -> bool {
        self.grant.as_ref().is_some_and(Grant::pending)
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn is_loopback(&self) -> bool {
        request_url(&self.url, self.endpoint).is_ok_and(|url| literal_loopback(&url))
    }

    pub(super) fn custom_allowed(cloud: &Value, provider: &str, row: &Value) -> bool {
        let overrides = &cloud["provider_options"];
        let options = &overrides[provider];
        if row["id"] != provider
            || (!overrides.is_null() && !overrides.is_object())
            || [row, options].into_iter().any(|item| {
                (!item.is_null() && !item.is_object())
                    || item.get("enabled").is_some_and(|v| v != true)
                    || item
                        .get("profile")
                        .is_some_and(|v| !v.as_object().is_some_and(|p| p.is_empty()))
            })
        {
            return false;
        }
        let Some(configured) = options.get("base_url") else {
            return true;
        };
        let (Some(base), Some(expected)) = (row["base_url"].as_str(), configured.as_str()) else {
            return false;
        };
        let base = base.trim_end_matches('/');
        base == expected.trim_end_matches('/')
            && base.len() <= 8192
            && parse_url(base, None).is_ok_and(|url| {
                url.as_str().trim_end_matches('/') == base
                    && !["%2f", "%5c", "%2e", "%25"]
                        .iter()
                        .any(|escape| url.path().to_ascii_lowercase().contains(escape))
            })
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
        if !Self::custom_allowed(&config["cloud"], provider, row)
            || (row["model"] != model
                && !row["models"]
                    .as_array()
                    .is_some_and(|models| models.iter().take(500).any(|entry| entry == model)))
        {
            return Err(ResponseError::Configuration);
        }
        Self::custom_endpoint(row, model)
    }

    pub(super) fn custom_endpoint(row: &Value, model: &str) -> Result<Self, ResponseError> {
        let base = row["base_url"]
            .as_str()
            .ok_or(ResponseError::Configuration)?;
        let option = |key: &str| match row.get(key) {
            None => Ok(""),
            Some(value) => value
                .as_str()
                .map(str::trim)
                .ok_or(ResponseError::Configuration),
        };
        let endpoint = match (option("api_style")?, option("wire_transport")?) {
            ("openai", "responses") | ("responses", "" | "responses") => Endpoint::Responses,
            ("openai" | "", "") => Endpoint::Cloud,
            ("anthropic", "") => Endpoint::Anthropic,
            ("gemini", "") => Endpoint::Gemini,
            _ => return Err(ResponseError::Configuration),
        };
        Self::new(endpoint, base, model, None)
    }

    pub fn anthropic(base_url: &str, model: &str) -> Result<Self, ResponseError> {
        Self::new(Endpoint::Anthropic, base_url, model, None)
    }

    pub fn responses(base_url: &str, model: &str) -> Result<Self, ResponseError> {
        Self::new(Endpoint::Responses, base_url, model, None)
    }

    pub fn gemini(base_url: &str, model: &str) -> Result<Self, ResponseError> {
        Self::new(Endpoint::Gemini, base_url, model, None)
    }

    pub fn endpoint(&self) -> Endpoint {
        self.endpoint
    }

    pub fn reasoning_efforts(&self) -> &[&'static str] {
        self.effort_policy().levels
    }

    pub fn default_reasoning_effort(&self) -> Option<&'static str> {
        self.effort_policy().default
    }

    pub fn with_reasoning_effort(mut self, effort: &str) -> Result<Self, ResponseError> {
        if self.enabled.is_some() || !self.reasoning_efforts().contains(&effort) {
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

    pub fn with_local_runtime(mut self, runtime: &str) -> Result<Self, ResponseError> {
        if self.endpoint != Endpoint::Local {
            return Err(ResponseError::Configuration);
        }
        self.local_adapter = match (self.llama_budget.is_some(), runtime) {
            (true, "llamacpp") => "llama_cpp.chat_completions",
            (false, "vllm") => "vllm.openai_chat_completions",
            (false, "mlx") => "mlx.openai_chat_completions",
            (false, "sglang") => "sglang.openai_chat_completions",
            (false, "openai_compatible") => "openai_compatible.openai_chat_completions",
            _ => return Err(ResponseError::Configuration),
        };
        Ok(self)
    }

    pub(super) fn new(
        endpoint: Endpoint,
        base: &str,
        model: &str,
        llama_budget: Option<i64>,
    ) -> Result<Self, ResponseError> {
        let base_url = base.trim().trim_end_matches('/').to_owned();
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
            } else if endpoint == Endpoint::Responses {
                headers.insert("accept", HeaderValue::from_static("text/event-stream"));
                "responses"
            } else {
                "chat/completions"
            };
            format!("{clean}{version}/{method}")
        };
        Ok(Self {
            endpoint,
            base_url,
            builtin: None,
            enabled: None,
            local_adapter: if llama_budget.is_some() {
                "llama_cpp.chat_completions"
            } else {
                "openai_compatible.openai_chat_completions"
            },
            url,
            model: model.to_owned(),
            headers,
            llama_budget,
            effort: None,
            grant: None,
            egress: None,
            workspace_reasoning: None,
            plan_summaries: false,
            google_project: None,
            google_chat: None,
            contract: None,
        })
    }

    pub fn with_api_key(mut self, credential: &str) -> Result<Self, ResponseError> {
        if self.grant.is_some() || self.builtin == Some(crate::credentials::subscription::CHATGPT) {
            return Err(ResponseError::Configuration);
        }
        if matches!(
            self.builtin,
            Some(
                "opencode-go"
                    | "opencode-zen"
                    | crate::credentials::subscription::WORKSPACE
                    | google::PROVIDER
            )
        ) {
            return self.with_bearer(credential);
        }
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
        if self.builtin.and_then(DesktopProvider::named).is_some()
            || self.grant.is_some()
            || (self.builtin.is_some()
                && !matches!(
                    self.builtin,
                    Some(
                        "opencode-go"
                            | "opencode-zen"
                            | crate::credentials::subscription::WORKSPACE
                            | google::PROVIDER
                    )
                )
                && matches!(self.endpoint, Endpoint::Gemini | Endpoint::Anthropic))
            || credential.trim().is_empty()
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
        self.prepare_inner(messages, options, None, false)
    }

    pub fn prepare_with_replay(
        &self,
        messages: &[Value],
        options: &ChatOptions,
        replay: &super::ResponsesReplay,
    ) -> Result<PreparedChatRequest, ResponseError> {
        self.prepare_inner(messages, options, Some(replay), false)
    }

    /// On an interactive turn, ask supported providers for their display text.
    /// Do this before the outbound checks and request binding.
    pub fn prepare_interactive(
        &self,
        messages: &[Value],
        options: &ChatOptions,
        replay: &super::ResponsesReplay,
    ) -> Result<PreparedChatRequest, ResponseError> {
        self.prepare_inner(messages, options, Some(replay), true)
    }

    fn prepare_inner(
        &self,
        messages: &[Value],
        options: &ChatOptions,
        replay: Option<&super::ResponsesReplay>,
        interactive: bool,
    ) -> Result<PreparedChatRequest, ResponseError> {
        if self.needs_credential()
            || self.grant.as_ref().is_some_and(|grant| !grant.current())
            || options.max_tokens == 0
            || !options.temperature.is_finite()
            || !options.top_p.is_finite()
        {
            return Err(ResponseError::Configuration);
        }
        let mut payload = super::profiles::prepare(self, options, messages)?;
        let plan = self.builtin == Some(crate::credentials::subscription::CHATGPT);
        if plan {
            if self.endpoint != Endpoint::Responses
                || self.base_url != super::chatgpt::BASE
                || self.url != super::chatgpt::RESPONSES
                || self
                    .grant
                    .as_ref()
                    .and_then(|grant| grant.principal.as_deref())
                    .is_none_or(str::is_empty)
                || payload["store"] != false
                || payload["stream"] != true
            {
                return Err(ResponseError::Configuration);
            }
            if interactive
                && self.plan_summaries
                && options.reasoning_budget != Some(0)
                && payload["reasoning"]["effort"] != "none"
            {
                payload["reasoning"]["summary"] = "auto".into();
            }
        }
        if interactive
            && self.endpoint == Endpoint::Gemini
            && self.builtin == Some("gemini")
            && self.reasoning_supported()
            && self.enabled != Some(false)
            && options.reasoning_budget != Some(0)
            && payload["generationConfig"]["thinkingConfig"]["includeThoughts"].is_null()
        {
            payload["generationConfig"]["thinkingConfig"]["includeThoughts"] = true.into();
        }
        let model = payload.get("model").cloned();
        if let Some(guard) = &self.egress {
            let cache = payload.get("prompt_cache_key").cloned();
            let tools = payload.get("tools").cloned();
            let choice = payload.get("tool_choice").cloned();
            guard.apply(&mut payload)?;
            if payload.get("model") != model.as_ref()
                || (plan && (payload["store"] != false || payload["stream"] != true))
                || payload.get("prompt_cache_key") != cache.as_ref()
                || payload.get("tools") != tools.as_ref()
                || payload.get("tool_choice") != choice.as_ref()
            {
                return Err(ResponseError::SecretEgress);
            }
        }
        let continuation = replay
            .map(|state| state.prepare(self, messages, &payload))
            .transpose()?
            .flatten();
        let helper = self.builtin.and_then(DesktopProvider::named);
        if let Some(desktop) = helper {
            let keyed = self.headers.contains_key(AUTHORIZATION);
            if self.endpoint != Endpoint::Cloud
                || !self.headers.contains_key(CONTENT_TYPE)
                || self.headers.len() != 1 + usize::from(keyed)
                || keyed != self.grant.is_some()
                || keyed
                    && (desktop != DesktopProvider::LmStudio
                        || self
                            .grant
                            .as_ref()
                            .is_none_or(|grant| !grant.current_desktop()))
            {
                return Err(ResponseError::Configuration);
            }
        }
        let google = self.google_request(messages, &payload, continuation.as_ref())?;
        let bound = plan
            || google.is_some()
            || helper.is_some()
            || self.builtin == Some(super::foundry::ID)
            || self.builtin == Some(super::builtin::CODEX)
            || self.builtin == Some(crate::credentials::subscription::WORKSPACE)
            || self.is_xai_subscription()
            || continuation.is_some()
            || self.egress.is_some();
        Ok(PreparedChatRequest {
            receipt: tokio::sync::watch::channel(Value::Object(Default::default())).0,
            endpoint: self.endpoint,
            url: self.url.clone(),
            headers: self.headers.clone(),
            destination: Destination {
                google,
                helper,
                contract: self.contract.clone(),
                url: self.url.clone(),
                headers: self.headers.clone(),
                endpoint: self.endpoint,
                model,
                payload_digest: bound
                    .then(|| PreparedChatRequest::payload_digest(&payload))
                    .transpose()?,
                grant: self.grant.clone(),
            },
            continuation,
            payload,
        })
    }
}

#[derive(Clone)]
pub struct ChatClient {
    client: Client,
    attached: Option<super::attachment::Guard>,
    borrowed: bool,
    identity: Option<Weak<()>>,
}

impl ChatClient {
    pub fn loopback() -> Result<Self, ResponseError> {
        Self::new()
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
            attached: None,
            borrowed: false,
            identity: None,
        })
    }

    pub(super) fn borrowed(client: Client) -> Self {
        Self {
            client,
            attached: None,
            borrowed: true,
            identity: None,
        }
    }

    pub(super) fn restricted(client: Client, guard: super::attachment::Guard) -> Self {
        Self {
            client,
            attached: Some(guard),
            borrowed: false,
            identity: None,
        }
    }

    pub(super) fn authorized(identity: Weak<()>) -> Result<Self, ResponseError> {
        let mut client = Self::new()?;
        client.identity = Some(identity);
        Ok(client)
    }

    pub async fn stream(
        &self,
        request: PreparedChatRequest,
        events: Sender<ModelEvent>,
        cancelled: impl Future<Output = ()>,
    ) -> Result<AssistantTurn, ResponseError> {
        self.stream_checked(request, events, cancelled, || Ok(()))
            .await
    }

    pub async fn stream_checked(
        &self,
        request: PreparedChatRequest,
        events: Sender<ModelEvent>,
        cancelled: impl Future<Output = ()>,
        current: impl FnOnce() -> Result<(), ResponseError>,
    ) -> Result<AssistantTurn, ResponseError> {
        let Some(guard) = &self.attached else {
            if let Some(link) = request
                .destination
                .grant
                .as_ref()
                .and_then(|g| g.desktop_session.clone())
            {
                return tokio::select! {
                    biased;
                    _ = link.revoked() => Err(ResponseError::Configuration),
                    result = self.send_request(request, events, cancelled, current) => result,
                };
            }
            return self.send_request(request, events, cancelled, current).await;
        };
        if !guard.validate(&request) {
            return Err(ResponseError::Configuration);
        }
        struct Sending<'a>(Option<&'a super::attachment::Guard>);
        impl Drop for Sending<'_> {
            fn drop(&mut self) {
                if let Some(guard) = self.0 {
                    guard.revoke();
                }
            }
        }
        let mut sending = Sending(Some(guard));
        tokio::task::yield_now().await;
        let result = tokio::select! {
            biased;
            _ = guard.revoked() => Err(ResponseError::Cancelled),
            result = self.send_request(request, events, cancelled, current) => result,
        };
        if result.is_ok() && guard.live() {
            sending.0 = None;
        } else if result.is_ok() {
            return Err(ResponseError::Cancelled);
        }
        result
    }

    async fn send_request(
        &self,
        mut request: PreparedChatRequest,
        events: Sender<ModelEvent>,
        cancelled: impl Future<Output = ()>,
        current: impl FnOnce() -> Result<(), ResponseError>,
    ) -> Result<AssistantTurn, ResponseError> {
        if request
            .destination
            .grant
            .as_ref()
            .is_some_and(Grant::legacy_subscription)
        {
            return Err(ResponseError::Configuration);
        }
        let url = request.validated_url(self.identity.as_ref())?;
        let tools = request.requests_ipython()?;
        let mut prior = request.gemini_ids();
        let google = request.destination.google.is_some();
        tokio::pin!(cancelled);
        let desktop = match (
            request.destination.helper,
            request.destination.grant.as_ref(),
        ) {
            (Some(DesktopProvider::LmStudio), Some(grant)) => {
                let link = grant
                    .desktop_session
                    .as_ref()
                    .ok_or(ResponseError::Configuration)?;
                Some(tokio::select! {
                    biased;
                    _ = &mut cancelled => return Err(ResponseError::Cancelled),
                    _ = events.closed() => return Err(ResponseError::Cancelled),
                    lease = link.acquire(grant) => lease?,
                })
            }
            (Some(_), Some(_)) => return Err(ResponseError::Configuration),
            _ => None,
        };
        let transport = if let Some(approved) = &desktop {
            approved.client()
        } else if request.destination.helper.is_some() {
            super::attachment::SingleConnection::new()
                .client()
                .map_err(|_| ResponseError::Transport)?
        } else {
            self.client.clone()
        };
        let builder = transport.post(url).headers(request.headers);
        let outbound = if let Some(wire) = request.destination.google {
            builder.body(wire.into_body()?)
        } else {
            if let Some(pending) = &request.continuation {
                pending.apply(&mut request.payload)?;
            }
            builder.json(&request.payload)
        }
        .build()
        .map_err(|_| ResponseError::Transport)?;
        if let Some(bytes) = outbound.body().and_then(reqwest::Body::as_bytes) {
            request.receipt.send_modify(|data| {
                data["wire_body_bytes"] = bytes.len().into();
            });
        }
        if let Some(helper) = request.destination.helper {
            let base = request
                .url
                .strip_suffix("/chat/completions")
                .ok_or(ResponseError::Configuration)?;
            let model = request
                .destination
                .model
                .as_ref()
                .and_then(Value::as_str)
                .ok_or(ResponseError::Configuration)?;
            tokio::select! {
                biased;
                _ = &mut cancelled => return Err(ResponseError::Cancelled),
                _ = events.closed() => return Err(ResponseError::Cancelled),
                result = helper.require(
                    &transport, base, model, request.destination.contract.as_deref(),
                    request.destination.headers.get(AUTHORIZATION),
                ) => result?,
            }
            if request
                .destination
                .grant
                .as_ref()
                .is_some_and(|grant| !grant.current_desktop())
            {
                return Err(ResponseError::Configuration);
            }
            current()?;
        } else if google || self.attached.is_some() {
            current()?;
        }
        let send = transport.execute(outbound);
        let response = tokio::select! {
            biased;
            _ = &mut cancelled => return Err(ResponseError::Cancelled),
            _ = events.closed() => return Err(ResponseError::Cancelled),
            result = send => result.map_err(|_| ResponseError::Transport)?,
        };
        let mut result = if self.attached.is_some() {
            response::read_attached(response, events, cancelled, request.receipt).await?
        } else if self.borrowed || desktop.is_some() {
            response::read_persistent(
                response,
                request.endpoint,
                events,
                cancelled,
                request.receipt,
            )
            .await?
        } else if google {
            response::read_google(
                response,
                request.endpoint,
                events,
                cancelled,
                request.receipt,
            )
            .await?
        } else {
            response::read_observed(
                response,
                request.endpoint,
                events,
                cancelled,
                request.receipt,
            )
            .await?
        };
        if google
            && request
                .destination
                .grant
                .as_ref()
                .is_none_or(|grant| !grant.current())
        {
            return Err(ResponseError::Configuration);
        }
        if !tools && !result.tool_calls.is_empty() {
            return Err(ResponseError::UnsolicitedTools);
        }
        if !google && request.endpoint == Endpoint::Gemini && !prior.is_empty() {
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
        if let Some(pending) = request.continuation {
            pending.record(&mut result)?;
        } else {
            result.strip_replay();
        }
        if let Some(approved) = desktop {
            approved.finish(
                request
                    .destination
                    .grant
                    .as_ref()
                    .ok_or(ResponseError::Configuration)?,
            )?;
        }
        Ok(result)
    }
}

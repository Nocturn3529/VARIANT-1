pub(super) mod failure;
pub(super) mod receipt;
mod tagged;

use super::{ChatEvent, ChatStream, Disposition, StreamError, ToolCall};
use serde::Serialize;
use serde_json::Value;
use std::future::Future;
use std::time::Duration;
use tokio::sync::mpsc::Sender;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Endpoint {
    Cloud,
    Local,
    Anthropic,
    Gemini,
    Responses,
}

impl Endpoint {
    pub(super) fn chat_completions(self) -> bool {
        matches!(self, Self::Cloud | Self::Local)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseError {
    Configuration,
    InvalidMessages,
    SecretEgress,
    UnsolicitedTools,
    Status(u16),
    Transport,
    Cancelled,
    Stream(StreamError),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub tool_prompt_tokens: Option<u64>,
}

impl std::fmt::Display for ResponseError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if matches!(self, Self::SecretEgress) {
            return formatter.write_str(
                "A possible secret was found. Start a new chat without it or switch to a local model.",
            );
        }
        write!(formatter, "Model request failed ({self:?})")
    }
}

impl std::error::Error for ResponseError {}

fn count(value: &Value) -> Option<u64> {
    const LIMIT: u64 = 1_000_000_000_000;
    match value {
        Value::Number(value) => value.as_f64().map(|v| (v as u64).min(LIMIT)),
        Value::String(value) => value
            .trim()
            .parse::<i128>()
            .ok()
            .map(|v| v.clamp(0, LIMIT as i128) as u64),
        _ => None,
    }
}

impl Usage {
    fn merge_google(&mut self, frame: &Value) {
        let candidates = count(&frame["candidatesTokenCount"]).or_else(|| {
            self.output_tokens
                .map(|n| n.saturating_sub(self.reasoning_tokens.unwrap_or_default()))
        });
        self.merge(frame);
        if candidates.is_some() || self.reasoning_tokens.is_some() {
            self.output_tokens = Some(
                candidates
                    .unwrap_or_default()
                    .saturating_add(self.reasoning_tokens.unwrap_or_default()),
            );
        }
    }

    pub fn merge(&mut self, frame: &Value) {
        let first = |names: &[&str]| {
            names
                .iter()
                .find_map(|key| frame.pointer(key).and_then(count))
        };
        self.input_tokens =
            first(&["/input_tokens", "/prompt_tokens", "/promptTokenCount"]).or(self.input_tokens);
        self.output_tokens = first(&[
            "/output_tokens",
            "/completion_tokens",
            "/candidatesTokenCount",
        ])
        .or(self.output_tokens);
        self.total_tokens = first(&["/total_tokens", "/totalTokenCount"]).or(self.total_tokens);
        self.cached_tokens = first(&[
            "/input_tokens_details/cached_tokens",
            "/prompt_tokens_details/cached_tokens",
            "/cache_read_input_tokens",
            "/cachedContentTokenCount",
            "/cached_input_tokens",
            "/cached_prompt_tokens",
            "/cached_tokens",
        ])
        .or(self.cached_tokens);
        self.reasoning_tokens = first(&[
            "/output_tokens_details/reasoning_tokens",
            "/completion_tokens_details/reasoning_tokens",
            "/reasoning_tokens",
            "/thoughtsTokenCount",
        ])
        .or(self.reasoning_tokens);
        self.cache_write_tokens = first(&[
            "/input_tokens_details/cache_write_tokens",
            "/prompt_tokens_details/cache_write_tokens",
            "/cache_creation_input_tokens",
            "/cache_write_input_tokens",
            "/cache_write_tokens",
        ])
        .or(self.cache_write_tokens);
        self.tool_prompt_tokens = first(&[
            "/toolUsePromptTokenCount",
            "/tool_prompt_tokens",
            "/tool_use_prompt_tokens",
        ])
        .or(self.tool_prompt_tokens);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ModelEvent {
    Text(String),
    Reasoning(String),
    Summary(String),
    ToolActivity(usize),
    Usage(Usage),
}

#[derive(Debug, Serialize)]
pub struct AssistantTurn {
    pub text: String,
    pub thinking: String,
    pub tool_calls: Vec<ToolCall>,
    pub disposition: Disposition,
    pub usage: Usage,
}

impl AssistantTurn {
    pub fn executable_calls(&self) -> impl Iterator<Item = &ToolCall> {
        self.tool_calls
            .iter()
            .filter(|call| self.disposition == Disposition::Tools && call.valid_ipython())
    }
}

struct Attempt {
    endpoint: Endpoint,
    google: bool,
    sender: Sender<ModelEvent>,
    turn: AssistantTurn,
    tagged: tagged::Tagged,
    receipt: receipt::Receipt,
}

impl Attempt {
    async fn content(&mut self, token: String, end: bool) -> Result<(), ResponseError> {
        let token = if self.endpoint.chat_completions() {
            let (thought, answer) = self.tagged.split(token, end);
            if !thought.is_empty() {
                self.turn.thinking.push_str(&thought);
                self.publish(ModelEvent::Reasoning(thought)).await?;
            }
            answer
        } else {
            token
        };
        if !token.is_empty() {
            self.turn.text.push_str(&token);
            self.publish(ModelEvent::Text(token)).await?;
        }
        Ok(())
    }

    async fn publish(&self, event: ModelEvent) -> Result<(), ResponseError> {
        self.sender
            .send(event)
            .await
            .map_err(|_| ResponseError::Cancelled)
    }

    async fn receive(&mut self, event: ChatEvent) -> Result<(), ResponseError> {
        receipt::observe(&self.receipt, &event.metadata);
        if let Some(usage) = event
            .metadata
            .get("usage")
            .filter(|value| value.is_object())
        {
            if self.google {
                self.turn.usage.merge_google(usage);
            } else {
                self.turn.usage.merge(usage);
            }
            self.publish(ModelEvent::Usage(self.turn.usage)).await?;
        }
        if self.endpoint == Endpoint::Local {
            receipt::timings(&self.receipt, &event.metadata["timings"]);
            if let Some(cached) = event.metadata.pointer("/timings/cache_n").and_then(count) {
                self.turn.usage.cached_tokens.get_or_insert(cached);
            }
        }
        let Some(delta) = event.delta else {
            return Ok(());
        };
        let direct = !delta.reasoning.is_empty();
        if direct && self.google {
            self.publish(ModelEvent::Reasoning(String::new())).await?;
        } else if direct {
            self.turn.thinking.push_str(&delta.reasoning);
            self.publish(ModelEvent::Reasoning(delta.reasoning)).await?;
        }
        if let Some(details) = delta.reasoning_details.as_array() {
            for part in details {
                if part["redacted"] == true || part["encrypted"] == true || part["private"] == true
                {
                    continue;
                }
                match part.get("type").and_then(Value::as_str) {
                    Some("reasoning.text") if !direct => {
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            self.publish(ModelEvent::Reasoning(text.to_owned())).await?;
                        }
                    }
                    Some("reasoning.summary") => {
                        if let Some(text) = part.get("summary").and_then(Value::as_str) {
                            self.publish(ModelEvent::Summary(text.to_owned())).await?;
                        }
                    }
                    _ => (),
                }
            }
        }
        let token = if delta.content.is_empty() && self.endpoint == Endpoint::Cloud {
            delta.refusal
        } else {
            delta.content
        };
        if !token.is_empty() {
            self.content(token, false).await?;
        }
        let activity = delta.tool_calls.as_array().map_or(delta.activity, Vec::len);
        if activity > 0 {
            self.publish(ModelEvent::ToolActivity(activity)).await?;
        }
        Ok(())
    }

    async fn consume(
        mut self,
        mut response: reqwest::Response,
        persistent: bool,
    ) -> Result<AssistantTurn, ResponseError> {
        receipt::status(&self.receipt, &response);
        if response.status() != reqwest::StatusCode::OK {
            return Err(ResponseError::Status(response.status().as_u16()));
        }
        let mut stream = ChatStream::for_endpoint(self.endpoint);
        stream.google = self.google;
        stream.tools.capture_replay = true;
        stream.receipt = Some(self.receipt.clone());
        if let Some(provider) = &mut stream.provider {
            provider.observe(&self.receipt);
        }
        let mut events = Vec::new();
        while !stream.done() {
            let Some(chunk) = tokio::time::timeout(Duration::from_secs(180), response.chunk())
                .await
                .map_err(|_| ResponseError::Transport)?
                .map_err(|_| ResponseError::Transport)?
            else {
                break;
            };
            for bytes in chunk.chunks(65536) {
                let result = stream.feed(bytes, |event| events.push(event));
                for event in events.drain(..) {
                    self.receive(event).await?;
                }
                result.map_err(ResponseError::Stream)?;
                if stream.done() {
                    break;
                }
            }
        }
        if persistent {
            tokio::time::timeout(Duration::from_secs(2), async {
                let mut remaining = 8192;
                while let Some(bytes) = response
                    .chunk()
                    .await
                    .map_err(|_| ResponseError::Transport)?
                {
                    if bytes.len() > remaining || !bytes.iter().all(u8::is_ascii_whitespace) {
                        return Err(ResponseError::Transport);
                    }
                    remaining -= bytes.len();
                }
                Ok(())
            })
            .await
            .map_err(|_| ResponseError::Transport)??;
            tokio::task::yield_now().await;
        }
        let result = stream.finish(|event| events.push(event));
        for event in events {
            self.receive(event).await?;
        }
        let completion = result.map_err(ResponseError::Stream)?;
        self.content(String::new(), true).await?;
        self.turn.disposition = completion.disposition;
        self.turn.tool_calls = completion.calls;
        if self.google {
            super::messages::google::private_calls(&mut self.turn)?;
        }
        Ok(self.turn)
    }
}

pub async fn read_chat_response(
    response: reqwest::Response,
    endpoint: Endpoint,
    sender: Sender<ModelEvent>,
    cancelled: impl Future<Output = ()>,
) -> Result<AssistantTurn, ResponseError> {
    let receipt = tokio::sync::watch::channel(Value::Null).0;
    let mut turn = read_observed(response, endpoint, sender, cancelled, receipt).await?;
    turn.strip_replay();
    Ok(turn)
}

pub(super) async fn read_observed(
    response: reqwest::Response,
    endpoint: Endpoint,
    sender: Sender<ModelEvent>,
    cancelled: impl Future<Output = ()>,
    receipt: receipt::Receipt,
) -> Result<AssistantTurn, ResponseError> {
    read_stream(response, endpoint, sender, cancelled, receipt, false, false).await
}

pub(super) async fn read_google(
    response: reqwest::Response,
    endpoint: Endpoint,
    sender: Sender<ModelEvent>,
    cancelled: impl Future<Output = ()>,
    receipt: receipt::Receipt,
) -> Result<AssistantTurn, ResponseError> {
    if endpoint != Endpoint::Gemini {
        return Err(ResponseError::Configuration);
    }
    read_stream(response, endpoint, sender, cancelled, receipt, true, false).await
}

pub(super) async fn read_attached(
    response: reqwest::Response,
    sender: Sender<ModelEvent>,
    cancelled: impl Future<Output = ()>,
    receipt: receipt::Receipt,
) -> Result<AssistantTurn, ResponseError> {
    if response.version() != reqwest::Version::HTTP_11
        || response
            .headers()
            .get_all(reqwest::header::CONNECTION)
            .iter()
            .any(|v| !v.as_bytes().eq_ignore_ascii_case(b"keep-alive"))
    {
        return Err(ResponseError::Transport);
    }
    read_persistent(response, Endpoint::Local, sender, cancelled, receipt).await
}

pub(super) async fn read_persistent(
    response: reqwest::Response,
    endpoint: Endpoint,
    sender: Sender<ModelEvent>,
    cancelled: impl Future<Output = ()>,
    receipt: receipt::Receipt,
) -> Result<AssistantTurn, ResponseError> {
    read_stream(response, endpoint, sender, cancelled, receipt, false, true).await
}

async fn read_stream(
    response: reqwest::Response,
    endpoint: Endpoint,
    sender: Sender<ModelEvent>,
    cancelled: impl Future<Output = ()>,
    receipt: receipt::Receipt,
    google: bool,
    attached: bool,
) -> Result<AssistantTurn, ResponseError> {
    let attempt = Attempt {
        google,
        tagged: tagged::Tagged::default(),
        receipt,
        endpoint,
        sender: sender.clone(),
        turn: AssistantTurn {
            text: String::new(),
            thinking: String::new(),
            tool_calls: Vec::new(),
            disposition: Disposition::Stop,
            usage: Usage::default(),
        },
    };
    tokio::select! {
        biased;
        _ = cancelled => Err(ResponseError::Cancelled),
        _ = sender.closed() => Err(ResponseError::Cancelled),
        result = attempt.consume(response, attached) => result,
    }
}

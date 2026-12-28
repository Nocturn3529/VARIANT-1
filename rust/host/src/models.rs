mod access;
mod attachment;
mod attachments;
mod budget;
mod builtin;
mod catalog;
pub mod chatgpt;
mod client;
mod desktop;
mod discovery;
mod efforts;
mod egress;
pub mod foundry;
mod hermes;
mod identity;
mod lmstudio;
mod local;
mod messages;
mod ollama;
mod outbound;
mod profiles;
mod providers;
mod response;
#[cfg(test)]
mod tests;
mod tools;

pub use access::{DesktopSession, ModelAccess};
pub use attachment::LocalAttachment;
pub use attachments::without_attachments;
pub use budget::{
    AdmittedRequest, BudgetExceeded, InputSize, PromptCount, RequestKind, RequestPlan,
    RequestPolicy,
};
pub use catalog::{CatalogModel, ModelCatalog};
pub use client::{ChatClient, ChatOptions, ChatProfile, PreparedChatRequest};
pub use desktop::DesktopProvider;
pub use discovery::{DiscoveredModels, Discovery};
pub use local::{LocalEngine, LocalEviction, LocalInstance, LocalLease, LocalPrewarm};
pub use messages::ResponsesReplay;
pub use response::{read_chat_response, AssistantTurn, Endpoint, ModelEvent, ResponseError, Usage};
use serde::Serialize;
use serde_json::Value;
pub use tools::ToolCall;
use tools::ToolCalls;

pub const MAX_FRAME_CHARS: usize = 4 * 1024 * 1024;

pub(crate) fn validate_messages(messages: &[Value]) -> bool {
    messages::render(messages, Endpoint::Cloud).is_ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamError {
    OversizedEvent,
    MalformedToolStream,
    MalformedEvent,
    IncompleteEof,
    ProviderError,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    Stop,
    Tools,
    Truncated,
    TruncatedTools,
    Aborted,
    Error,
}

#[derive(Debug, Default, Serialize)]
pub struct Diagnostics {
    pub data_lines: u64,
    pub json_events: u64,
    pub malformed_events: u64,
    pub terminal_kind: &'static str,
}

#[derive(Debug, Serialize)]
pub struct ChatEvent {
    pub metadata: Value,
    pub delta: Option<Delta>,
}

#[derive(Debug, Default, Serialize)]
pub struct Delta {
    pub content: String,
    pub refusal: String,
    pub reasoning: String,
    pub reasoning_details: Value,
    pub finish_reason: String,
    tool_calls: Value,
    #[serde(skip)]
    activity: usize,
}

#[derive(Debug)]
pub struct Completion {
    pub disposition: Disposition,
    pub calls: Vec<ToolCall>,
}

pub struct ChatStream {
    max_chars: usize,
    google: bool,
    line: Vec<u8>,
    diagnostics: Diagnostics,
    finish: Option<Disposition>,
    tools: ToolCalls,
    provider: Option<Box<providers::Provider>>,
    receipt: Option<response::receipt::Receipt>,
    failed: Option<StreamError>,
    closed: bool,
}

impl Default for ChatStream {
    fn default() -> Self {
        Self::new(MAX_FRAME_CHARS)
    }
}

impl ChatStream {
    pub fn new(max_chars: usize) -> Self {
        Self {
            max_chars: max_chars.clamp(1, MAX_FRAME_CHARS),
            google: false,
            line: Vec::new(),
            diagnostics: Diagnostics::default(),
            finish: None,
            tools: ToolCalls::default(),
            provider: None,
            receipt: None,
            failed: None,
            closed: false,
        }
    }

    pub fn for_endpoint(endpoint: Endpoint) -> Self {
        Self {
            provider: providers::Provider::new(endpoint).map(Box::new),
            ..Self::default()
        }
    }

    pub fn diagnostics(&self) -> &Diagnostics {
        &self.diagnostics
    }

    pub fn done(&self) -> bool {
        self.diagnostics.terminal_kind == "done"
    }

    pub fn feed(
        &mut self,
        bytes: &[u8],
        mut emit: impl FnMut(ChatEvent),
    ) -> Result<(), StreamError> {
        if let Some(failure) = self.failed {
            return Err(failure);
        }
        if self.closed {
            return Err(StreamError::Closed);
        }
        for part in bytes.split_inclusive(|byte| matches!(byte, b'\n' | b'\r')) {
            if self.done() || self.failed.is_some() {
                break;
            }
            let end = matches!(part.last(), Some(b'\n' | b'\r'));
            let segment = &part[..part.len() - usize::from(end)];
            if self.line.len().saturating_add(segment.len()) > self.max_chars * 4 + 64 {
                self.failed = Some(StreamError::OversizedEvent);
                return Err(StreamError::OversizedEvent);
            }
            self.line.extend_from_slice(segment);
            if end {
                let result = self.parse_line(&mut emit);
                self.line.clear();
                match result {
                    Ok(Some(event)) => emit(event),
                    Ok(None) => (),
                    Err(err) => {
                        self.failed = Some(err);
                        return Err(err);
                    }
                }
            }
        }
        self.failed.map_or(Ok(()), Err)
    }

    fn parse_line(
        &mut self,
        emit: &mut impl FnMut(ChatEvent),
    ) -> Result<Option<ChatEvent>, StreamError> {
        let line = String::from_utf8_lossy(&self.line);
        let Some(data) = line.trim().strip_prefix("data:").map(str::trim) else {
            return Ok(None);
        };
        if data.is_empty() {
            return Ok(None);
        }
        self.diagnostics.data_lines += 1;
        if data.len() > self.max_chars && data.chars().count() > self.max_chars {
            return Err(StreamError::OversizedEvent);
        }
        if matches!(line, std::borrow::Cow::Owned(_)) {
            self.diagnostics.malformed_events += 1;
            if self.provider.is_some() {
                return Err(StreamError::MalformedEvent);
            }
            return Ok(None);
        }
        if data == "[DONE]" {
            self.diagnostics.terminal_kind = "done";
            return Ok(None);
        }
        let Some(mut payload) = parse_json(data).filter(Value::is_object) else {
            self.diagnostics.malformed_events += 1;
            if self.provider.is_some() {
                return Err(StreamError::MalformedEvent);
            }
            return Ok(None);
        };
        self.diagnostics.json_events += 1;
        if self.google {
            payload = response::failure::google_frame(payload)?;
        }
        if let Some(receipt) = self.receipt.as_ref() {
            if let Some(event) = response::failure::capture(receipt, &mut payload) {
                self.failed = Some(StreamError::ProviderError);
                return Ok(Some(event));
            }
        }
        let envelope = payload.as_object_mut().unwrap();
        if envelope.get("error").is_some_and(nonempty) {
            self.failed = Some(StreamError::ProviderError);
            return Ok(Some(ChatEvent {
                metadata: payload,
                delta: None,
            }));
        }
        if let Some(provider) = self.provider.as_mut() {
            provider.receive(payload, data.len(), &mut self.tools, emit)?;
            if let Some(finish) = provider.finish() {
                self.diagnostics.terminal_kind = if provider.done() {
                    "done"
                } else {
                    "finish_reason"
                };
                self.finish = Some(finish);
            }
            return Ok(None);
        }
        let mut choices = envelope.remove("choices").unwrap_or_default();
        if !choices.is_null() && !choices.is_array() {
            self.diagnostics.malformed_events += 1;
            return Ok(None);
        }
        let Some(choice) = choices
            .as_array_mut()
            .and_then(|choices| choices.first_mut())
        else {
            return Ok(Some(ChatEvent {
                metadata: payload,
                delta: None,
            }));
        };
        if !choice.is_object()
            || choice.get("index").is_some_and(|v| {
                !v.is_null() && !matches!(v.as_u64(), Some(0)) && v.as_str() != Some("0")
            })
            || choice
                .get("finish_reason")
                .is_some_and(|v| !v.is_null() && !v.is_string())
            || choice
                .get("delta")
                .is_some_and(|value| !value.is_null() && !value.is_object())
        {
            self.diagnostics.malformed_events += 1;
            return Ok(None);
        }
        let reason = choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let mut delta = Delta {
            finish_reason: reason.to_owned(),
            ..Delta::default()
        };
        if let Some(raw) = choice.get_mut("delta").and_then(Value::as_object_mut) {
            delta.content = take_text(raw.remove("content"));
            delta.refusal = take_text(raw.remove("refusal"));
            if !["redacted", "encrypted", "private"]
                .iter()
                .any(|k| raw.get(*k) == Some(&Value::Bool(true)))
            {
                delta.reasoning = [
                    "reasoning_content",
                    "reasoning",
                    "reasoning_text",
                    "thinking",
                ]
                .into_iter()
                .map(|key| take_text(raw.remove(key)))
                .find(|text| !text.is_empty())
                .unwrap_or_default();
                delta.reasoning_details = raw.remove("reasoning_details").unwrap_or_default();
            }
            delta.tool_calls = raw.remove("tool_calls").unwrap_or_default();
        }
        if !delta.tool_calls.is_null() && !delta.tool_calls.is_array() {
            return Err(StreamError::MalformedToolStream);
        }
        if nonempty(&delta.tool_calls) {
            if self.finish.is_some() {
                return Err(StreamError::MalformedToolStream);
            }
            self.tools.push(&delta.tool_calls, data.len())?;
        }
        if !delta.finish_reason.is_empty() {
            self.diagnostics.terminal_kind = "finish_reason";
            let reason = delta.finish_reason.to_ascii_lowercase().replace('-', "_");
            let next = match reason.as_str() {
                "cancelled" | "canceled" | "aborted" => Disposition::Aborted,
                "failed" | "error" | "content_filter" => Disposition::Error,
                "length" | "max_tokens" | "max_output_tokens" => Disposition::Truncated,
                _ if reason.starts_with("length:") => Disposition::Truncated,
                _ => Disposition::Stop,
            };
            if !matches!(self.finish, Some(Disposition::Error | Disposition::Aborted))
                && (self.finish != Some(Disposition::Truncated) || next != Disposition::Stop)
            {
                self.finish = Some(next);
            }
        }
        Ok(Some(ChatEvent {
            metadata: payload,
            delta: Some(delta),
        }))
    }

    pub fn finish(&mut self, emit: impl FnMut(ChatEvent)) -> Result<Completion, StreamError> {
        let result = self.feed(b"\n", emit);
        self.closed = true;
        result?;
        if self.diagnostics.terminal_kind.is_empty() {
            return Err(StreamError::IncompleteEof);
        }
        if let Some(provider) = self.provider.as_ref() {
            provider.validate(!self.tools.is_empty())?;
        }
        if !self.tools.is_empty() && self.diagnostics.malformed_events > 0 {
            return Err(StreamError::MalformedToolStream);
        }
        let mut disposition = self.finish.unwrap_or(Disposition::Stop);
        let calls = if matches!(disposition, Disposition::Aborted | Disposition::Error) {
            Vec::new()
        } else {
            std::mem::take(&mut self.tools).complete()?
        };
        if self.provider.is_some()
            && disposition == Disposition::Stop
            && calls.iter().any(|call| call.argument_error.is_some())
        {
            return Err(StreamError::MalformedToolStream);
        }
        match disposition {
            Disposition::Truncated if !calls.is_empty() => {
                disposition = Disposition::TruncatedTools
            }
            Disposition::Stop if !calls.is_empty() => disposition = Disposition::Tools,
            _ => (),
        }
        Ok(Completion { disposition, calls })
    }
}

fn nonempty(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

fn take_text(value: Option<Value>) -> String {
    match value {
        Some(Value::String(text)) => text,
        _ => String::new(),
    }
}

fn parse_json(text: &str) -> Option<Value> {
    for object in text.split('{').skip(1) {
        let first = object.trim_ascii_start();
        if first.starts_with(r#""$"#) || first.starts_with(r#""\u0024"#) {
            let mut key = serde_json::Deserializer::from_str(first).into_iter::<String>();
            if matches!(key.next(), Some(Ok(name)) if name == "$serde_json::private::Number") {
                return None;
            }
        }
    }
    serde_json::from_str(text).ok()
}

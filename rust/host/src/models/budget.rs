use super::ChatOptions;
use serde_json::Value;
use std::{fmt, sync::LazyLock};

const FRAME_RESERVE: u64 = 256;
const IMAGE_TOKENS: u64 = 2_048;
const UNKNOWN_LOCAL: u64 = 8_192;
const UNKNOWN_CLOUD: u64 = 32_768;

static SCHEMA_TOKENS: LazyLock<u64> = LazyLock::new(|| {
    let schema: Value = serde_json::from_str(include_str!("ipython.json"))
        .expect("invalid bundled ipython tool definition");
    (schema.to_string().chars().count() as u64).div_ceil(3)
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    Chat,
    PlainChat,
    Worker,
    Gateway,
    Compaction,
}

#[derive(Debug, Clone, Copy)]
pub struct RequestPolicy {
    temperature: f64,
    top_p: f64,
    gateway_tokens: u32,
    reasoning_tokens: i64,
}

#[derive(Debug, Clone, Copy)]
pub enum PromptCount {
    Exact(u64),
    Estimated(u64),
}

pub struct RequestPlan {
    pub options: ChatOptions,
    pub fallback_context: bool,
    context_limit: u64,
    input_size: InputSize,
}

#[derive(Debug, Clone)]
pub struct AdmittedRequest {
    pub options: ChatOptions,
    pub prompt_tokens: u64,
    pub exact: bool,
    pub context_limit: u64,
    pub prompt_limit: u64,
    pub output_reserve: u32,
    pub fallback_context: bool,
    pub input_size: InputSize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetExceeded {
    pub prompt_tokens: u64,
    pub exact: bool,
    pub context_limit: u64,
    pub prompt_limit: u64,
    pub output_reserve: u32,
    pub fallback_context: bool,
}

impl fmt::Display for BudgetExceeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let precision = if self.exact { "" } else { "approximately " };
        let source = if self.fallback_context {
            "internal request budget"
        } else {
            "context window"
        };
        write!(
            f,
            "This request needs {precision}{} input tokens. The {}-token {source} allows {} input tokens after reserving {} for the response and {FRAME_RESERVE} for framing. Shorten the input or choose a larger-context model.",
            self.prompt_tokens, self.context_limit, self.prompt_limit, self.output_reserve
        )
    }
}

impl std::error::Error for BudgetExceeded {}

fn number(value: &Value, default: f64) -> f64 {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(default)
}

fn integer(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str()?.trim().parse().ok())
}

fn text_len(text: &str) -> u64 {
    text.chars().count() as u64
}

#[derive(Default, Clone, Copy, Debug)]
pub struct InputSize {
    pub messages: u64,
    pub tools: u64,
    pub other: u64,
}

impl InputSize {
    pub fn total(self) -> u64 {
        self.messages + self.tools + self.other
    }

    pub fn projected(history: &[Value]) -> u64 {
        text_size(history).0.total() / 3
    }
}

fn text_size(history: &[Value]) -> (InputSize, InputSize) {
    let mut text = InputSize::default();
    let mut images = InputSize::default();
    for message in history {
        let (chars, pictures) = match message["role"].as_str() {
            Some("system" | "developer") => (&mut text.other, &mut images.other),
            Some("tool") => (&mut text.tools, &mut images.tools),
            _ => (&mut text.messages, &mut images.messages),
        };
        let content = &message["content"];
        if let Some(text) = content.as_str() {
            *chars += text_len(text);
        }
        for part in content.as_array().into_iter().flatten() {
            if matches!(
                part["type"].as_str(),
                Some("image" | "image_url" | "input_image")
            ) {
                *pictures += 1;
            } else if let Some(text) = part
                .as_str()
                .or_else(|| part["text"].as_str())
                .or_else(|| part["content"].as_str())
            {
                *chars += text_len(text);
            }
        }
        for call in message["tool_calls"].as_array().into_iter().flatten() {
            let function = &call["function"];
            text.tools += function["name"].as_str().map_or(0, text_len);
            text.tools += match &function["arguments"] {
                Value::Null => 0,
                Value::String(text) => text_len(text),
                value => text_len(&value.to_string()),
            };
        }
        if message["role"] == "tool" {
            let mut separated = content.as_str().is_some_and(|s| !s.is_empty());
            for part in message["attachments"].as_array().into_iter().flatten() {
                if let Some(value) = part["text"].as_str() {
                    text.tools += text_len(value) + if separated { 2 } else { 0 };
                    separated = true;
                } else {
                    images.tools += 1;
                }
            }
        }
    }
    (text, images)
}

fn estimate(history: &[Value], ipython: bool) -> InputSize {
    let (text, images) = text_size(history);
    let schema = if ipython { *SCHEMA_TOKENS } else { 0 };
    InputSize {
        messages: text.messages / 3 + images.messages * IMAGE_TOKENS,
        tools: text.tools / 3 + images.tools * IMAGE_TOKENS + schema,
        other: text.total() / 3 - text.messages / 3 - text.tools / 3
            + images.other * IMAGE_TOKENS
            + 8 * history.len() as u64
            + 64,
    }
}

impl RequestPolicy {
    pub fn from_settings(settings: &Value) -> Self {
        let sampling = &settings["sampling"];
        let defaults = ChatOptions::default();
        Self {
            temperature: number(&sampling["temperature"], defaults.temperature),
            top_p: number(&sampling["top_p"], defaults.top_p),
            gateway_tokens: integer(&sampling["max_tokens"])
                .and_then(|v| u32::try_from(v).ok())
                .filter(|&v| v > 0)
                .unwrap_or(defaults.max_tokens),
            reasoning_tokens: match integer(&sampling["reasoning_max_tokens"]) {
                Some(n) if n < 0 => 1,
                value => value.unwrap_or(1_024),
            },
        }
    }

    pub fn preflight(
        &self,
        kind: RequestKind,
        local: bool,
        limit: Option<u64>,
        history: &[Value],
        exact: Option<u64>,
    ) -> Result<AdmittedRequest, BudgetExceeded> {
        self.plan(kind, local, limit, history)
            .admit(exact.map(PromptCount::Exact))
    }

    pub fn plan(
        &self,
        kind: RequestKind,
        local: bool,
        limit: Option<u64>,
        history: &[Value],
    ) -> RequestPlan {
        let limit = limit.filter(|&v| v > 0);
        let context_limit = limit.unwrap_or(if local { UNKNOWN_LOCAL } else { UNKNOWN_CLOUD });
        let requested = match kind {
            RequestKind::Chat => 16_000,
            RequestKind::PlainChat => 1_536,
            RequestKind::Worker => 1_024,
            RequestKind::Gateway => self.gateway_tokens,
            RequestKind::Compaction => 1_900,
        };
        let output_reserve = u64::from(requested).min(context_limit / 2).max(1) as u32;
        let ipython = !matches!(kind, RequestKind::Gateway | RequestKind::Compaction);
        RequestPlan {
            input_size: estimate(history, ipython),
            options: ChatOptions {
                max_tokens: output_reserve,
                temperature: if kind == RequestKind::Compaction {
                    0.2
                } else {
                    self.temperature
                },
                top_p: self.top_p,
                reasoning_budget: (!local).then_some(self.reasoning_tokens),
                ipython,
                json_mode: false,
            },
            context_limit,
            fallback_context: limit.is_none(),
        }
    }
}

impl RequestPlan {
    pub fn admit(self, count: Option<PromptCount>) -> Result<AdmittedRequest, BudgetExceeded> {
        let Self {
            input_size,
            options,
            context_limit,
            fallback_context,
        } = self;
        let output_reserve = options.max_tokens;
        let prompt_limit = context_limit.saturating_sub(FRAME_RESERVE + u64::from(output_reserve));
        let (prompt_tokens, exact) = match count {
            Some(PromptCount::Exact(n)) => (n, true),
            Some(PromptCount::Estimated(n)) => (input_size.total().max(n), false),
            None => (input_size.total(), false),
        };
        if prompt_tokens > prompt_limit {
            return Err(BudgetExceeded {
                prompt_tokens,
                exact,
                context_limit,
                prompt_limit,
                output_reserve,
                fallback_context,
            });
        }
        Ok(AdmittedRequest {
            input_size,
            options,
            prompt_tokens,
            exact,
            context_limit,
            prompt_limit,
            output_reserve,
            fallback_context,
        })
    }
}

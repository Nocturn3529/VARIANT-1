use super::{LocalLease, Server};
use crate::models::{Endpoint, PreparedChatRequest, PromptCount};
use anyhow::{ensure, Result};
use reqwest::StatusCode;
use serde::{
    de::{IgnoredAny, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use zeroize::Zeroizing;

const TIMEOUT: Duration = Duration::from_secs(8);
const MAX_BYTES: usize = 8 * 1024 * 1024;
const TEMPLATE_FIELDS: [&str; 5] = [
    "messages",
    "tools",
    "tool_choice",
    "reasoning_budget",
    "chat_template_kwargs",
];

#[derive(Deserialize)]
struct Reply {
    input_tokens: Option<u64>,
    prompt: Option<String>,
    tokens: Option<TokenLength>,
    error: Option<IgnoredAny>,
}

struct TokenLength(u64);
impl<'de> Deserialize<'de> for TokenLength {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct Length;
        impl<'de> Visitor<'de> for Length {
            type Value = TokenLength;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an array of token IDs")
            }
            fn visit_seq<S: SeqAccess<'de>>(
                self,
                mut seq: S,
            ) -> std::result::Result<Self::Value, S::Error> {
                let mut n = 0;
                while seq.next_element::<u32>()?.is_some() {
                    n += 1;
                }
                Ok(TokenLength(n))
            }
        }
        d.deserialize_seq(Length)
    }
}

enum Counter {
    Unsupported,
    Counted(Reply),
}

async fn post(server: &Server, suffix: &str, body: &[u8], limit: usize) -> Option<Counter> {
    if !server.alive() || body.len() > MAX_BYTES {
        return None;
    }
    let mut response = server
        .client
        .post(format!("{}{suffix}", server.base))
        .timeout(TIMEOUT)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_owned())
        .send()
        .await
        .ok()?;
    match response.status() {
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED => {
            return Some(Counter::Unsupported)
        }
        StatusCode::OK => (),
        _ => return None,
    }
    if response.content_length().is_some_and(|n| n > limit as u64) {
        return None;
    }
    let mut bytes = Zeroizing::new(Vec::new());
    while let Some(part) = response.chunk().await.ok()? {
        if part.len() > limit - bytes.len() {
            return None;
        }
        bytes.extend_from_slice(&part);
    }
    if bytes.trim_ascii_start().first() != Some(&b'{') {
        return None;
    }
    let reply = serde_json::from_slice::<Reply>(&bytes).ok()?;
    (reply.error.is_none() && server.alive()).then_some(Counter::Counted(reply))
}

fn flatten(messages: &[Value], payload: &Value) -> String {
    let mut chunks = Vec::new();
    for message in messages {
        if let Some(content) = message["content"].as_str() {
            chunks.push(content);
        }
        for part in message["content"].as_array().into_iter().flatten() {
            if let Some(text) = part["text"].as_str() {
                chunks.push(text);
            }
        }
        for call in message["tool_calls"].as_array().into_iter().flatten() {
            for key in ["name", "arguments"] {
                chunks.push(call["function"][key].as_str().unwrap_or_default());
            }
        }
    }
    let schema;
    if let Some(tools) = payload.get("tools") {
        schema = tools.to_string();
        chunks.push(&schema);
    }
    chunks.join("\n")
}

async fn measure(server: &Server, payload: &Value) -> Option<PromptCount> {
    let messages = payload["messages"]
        .as_array()
        .filter(|rows| !rows.is_empty())?;
    let template = TEMPLATE_FIELDS
        .into_iter()
        .filter_map(|key| Some((key, payload.get(key)?)))
        .collect::<BTreeMap<_, _>>();
    let body = Zeroizing::new(serde_json::to_vec(&template).ok()?);
    let native = post(
        server,
        "/v1/chat/completions/input_tokens",
        &body,
        16 * 1024,
    )
    .await?;
    if let Counter::Counted(native) = native {
        return native
            .input_tokens
            .filter(|&n| n > 0)
            .map(PromptCount::Exact);
    }
    if messages.iter().any(|m| {
        m["content"].as_array().is_some_and(|parts| {
            parts
                .iter()
                .any(|p| p["type"] != "text" || !p["text"].is_string())
        })
    }) {
        return None;
    }
    let (prompt, overhead) = match post(server, "/apply-template", &body, MAX_BYTES).await? {
        Counter::Counted(rendered) => (rendered.prompt?, 0),
        Counter::Unsupported => (flatten(messages, payload), 6 * messages.len() as u64),
    };
    if prompt.is_empty() {
        return None;
    }
    let text = Zeroizing::new(serde_json::to_vec(&json!({"content":prompt})).ok()?);
    match post(server, "/tokenize", &text, MAX_BYTES).await? {
        Counter::Counted(row) => {
            let TokenLength(n) = row.tokens?;
            (n > 0).then_some(PromptCount::Estimated(n + overhead))
        }
        Counter::Unsupported => None,
    }
}

impl LocalLease {
    pub async fn count_prompt(&self, request: &PreparedChatRequest) -> Result<Option<PromptCount>> {
        if self.server.instance_id().is_none() {
            return Ok(None);
        }
        ensure!(
            request.endpoint == Endpoint::Local
                && request.url == self.profile.url()
                && self.profile.base_url() == self.server.base
                && request.headers == self.profile.headers
                && request.payload.get("model").is_none(),
            "local prompt does not match the loaded model"
        );
        self.require_live()?;
        let count = tokio::time::timeout(TIMEOUT, measure(&self.server, &request.payload))
            .await
            .ok()
            .flatten();
        self.require_live()?;
        Ok(count)
    }

    fn require_live(&self) -> Result<()> {
        let state = self.engine.state();
        ensure!(
            !*self.engine.0.shutdown.borrow()
                && state
                    .live
                    .as_ref()
                    .is_some_and(|running| Arc::ptr_eq(running, &self.server))
                && self.server.alive()
                && state.selected.stamps()? == self.server.stamps,
            "the loaded local model changed during input sizing"
        );
        Ok(())
    }
}

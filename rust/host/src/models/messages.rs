pub(super) mod google;

use super::attachments::{Budget, ToolParts};
use super::builtin::{CODEX, CODEX_RESPONSES};
use super::{
    parse_json, AssistantTurn, ChatProfile, Disposition, Endpoint, ResponseError, ToolCall,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

fn source_id(value: &Value) -> &str {
    value.as_str().unwrap_or_default().trim()
}

fn wire_id(
    source: &str,
    ordinal: usize,
    used: &mut HashSet<String>,
    signed: bool,
) -> Result<String, ResponseError> {
    let mut clean = String::new();
    let mut replacing = false;
    for character in source.chars() {
        let safe = character.is_ascii_alphanumeric() || "_.:-".contains(character);
        if safe {
            clean.push(character);
        } else if !replacing {
            clean.push('_');
        }
        replacing = !safe;
        if clean.len() == 160 {
            break;
        }
    }
    if clean.is_empty() {
        clean = format!("call_{ordinal}");
    }
    if used.insert(clean.clone()) {
        return Ok(clean);
    }
    if signed {
        return Err(ResponseError::InvalidMessages);
    }
    let mut index = ordinal;
    loop {
        let suffix = format!("__{index}");
        let value = format!(
            "{}{}",
            &clean[..clean.len().min(160 - suffix.len())],
            suffix
        );
        if used.insert(value.clone()) {
            return Ok(value);
        }
        index += 1;
    }
}

fn content(raw: &Value, role: &str, endpoint: Endpoint) -> Result<Vec<Value>, ResponseError> {
    let parts = match raw {
        Value::Null => return Ok(Vec::new()),
        Value::String(_) => std::slice::from_ref(raw),
        Value::Array(items) => items.as_slice(),
        _ => return Err(ResponseError::InvalidMessages),
    };
    let mut blocks = Vec::with_capacity(parts.len());
    let mut budget = Budget::default();
    for part in parts {
        let text = if let Some(text) = part.as_str() {
            text
        } else {
            match part["type"].as_str() {
                Some("text" | "input_text" | "output_text") => part["text"]
                    .as_str()
                    .ok_or(ResponseError::InvalidMessages)?,
                Some("image" | "image_url" | "input_image") if role == "user" => {
                    blocks.push(budget.image(part, endpoint, false)?);
                    continue;
                }
                _ => return Err(ResponseError::InvalidMessages),
            }
        };
        if !text.is_empty() || endpoint.chat_completions() {
            blocks.push(if endpoint == Endpoint::Gemini {
                json!({"text":text})
            } else {
                json!({"type":"text","text":text})
            });
        }
    }
    Ok(blocks)
}

fn chat_content(mut parts: Vec<Value>) -> Value {
    if parts.iter().all(|part| part["type"] == "text") {
        Value::String(
            parts
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect(),
        )
    } else {
        parts.sort_by_key(|part| part["type"] != "text");
        Value::Array(parts)
    }
}

fn tool_args(value: &Value) -> Result<Value, ResponseError> {
    let args = match value {
        Value::Null => return Ok(json!({})),
        Value::Object(_) => return Ok(value.clone()),
        Value::String(text) if text.is_empty() => return Ok(json!({})),
        Value::String(text) => parse_json(text).filter(Value::is_object),
        _ => None,
    };
    args.ok_or(ResponseError::InvalidMessages)
}

struct Link {
    wire: String,
    name: String,
}

fn tool_result(
    raw: &Value,
    id: &str,
    link: Link,
    endpoint: Endpoint,
    observations: &mut ToolParts,
) -> Result<Value, ResponseError> {
    let mut output = match &raw["content"] {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    observations.collect(raw, id, endpoint, &mut output)?;
    Ok(match endpoint {
        Endpoint::Cloud | Endpoint::Local => {
            json!({"role":"tool","tool_call_id":link.wire,"content":output})
        }
        Endpoint::Responses => {
            json!({"type":"function_call_output","call_id":link.wire,"output":output})
        }
        Endpoint::Anthropic => {
            let mut block = json!({"type":"tool_result","tool_use_id":link.wire,"content":output});
            if raw["is_error"] == true {
                block["is_error"] = json!(true);
            }
            block
        }
        Endpoint::Gemini => {
            json!({"functionResponse":{"id":link.wire,"name":link.name,"response":{"result":output}}})
        }
    })
}

fn tool_call(
    call: &Value,
    id: &str,
    used: &mut HashSet<String>,
    endpoint: Endpoint,
    position: (usize, usize),
) -> Result<(Link, Value), ResponseError> {
    let name = source_id(&call["function"]["name"]);
    if name.is_empty() {
        return Err(ResponseError::InvalidMessages);
    }
    let args = tool_args(&call["function"]["arguments"])?;
    let replay = &call["provider_replay"]["gemini"];
    let signature = replay["thought_signature"]
        .as_str()
        .filter(|s| !s.is_empty());
    let source = if endpoint == Endpoint::Gemini {
        replay["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
    } else {
        id
    };
    let wire = wire_id(
        source,
        used.len(),
        used,
        endpoint == Endpoint::Gemini && signature.is_some(),
    )?;
    let part = match endpoint {
        Endpoint::Cloud | Endpoint::Local => json!({
            "id":wire,"type":"function","function":{"name":name,"arguments":args.to_string()}
        }),
        Endpoint::Responses => {
            let item = call["provider_replay"]["responses"]["item_id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("fc_c{}_{}", position.0, position.1));
            json!({"type":"function_call","id":item,"call_id":wire,"name":name,"arguments":args.to_string()})
        }
        Endpoint::Anthropic => json!({"type":"tool_use","id":wire,"name":name,"input":args}),
        Endpoint::Gemini => {
            let mut part = json!({"functionCall":{"id":wire,"name":name,"args":args}});
            if let Some(signature) = signature {
                part["thoughtSignature"] = json!(signature);
            }
            part
        }
    };
    Ok((
        Link {
            wire,
            name: name.to_owned(),
        },
        part,
    ))
}

fn append(rendered: &mut Vec<Value>, role: &str, blocks: Vec<Value>, endpoint: Endpoint) {
    if blocks.is_empty() {
        return;
    }
    if endpoint == Endpoint::Responses {
        for mut block in blocks {
            if block["type"] == "text" || block["type"] == "input_image" {
                if block["type"] == "text" {
                    block["type"] = json!(if role == "assistant" {
                        "output_text"
                    } else {
                        "input_text"
                    });
                }
                let mut row = json!({"type":"message","role":role});
                row["content"] = Value::Array(vec![block]);
                if role == "assistant" {
                    row["status"] = json!("completed");
                }
                rendered.push(row);
            } else {
                rendered.push(block);
            }
        }
        return;
    }
    let (role, key, merge) = match (endpoint, role) {
        (Endpoint::Gemini, "assistant") => ("model", "parts", false),
        (Endpoint::Gemini, _) => ("user", "parts", true),
        (_, "tool") => ("user", "content", true),
        _ => (role, "content", true),
    };
    if merge {
        if let Some(previous) = rendered.last_mut().filter(|row| row["role"] == role) {
            previous[key].as_array_mut().unwrap().extend(blocks);
            return;
        }
    }
    let mut row = json!({"role":role});
    row[key] = Value::Array(blocks);
    rendered.push(row);
}

pub(super) fn render(
    messages: &[Value],
    endpoint: Endpoint,
) -> Result<(String, Vec<Value>), ResponseError> {
    let mut used = HashSet::new();
    let mut pending = HashMap::<String, Link>::new();
    let mut observations = ToolParts::default();
    let mut rendered = Vec::with_capacity(messages.len());
    let mut system = Vec::new();
    for (number, raw) in messages.iter().enumerate() {
        let role = source_id(&raw["role"]).to_ascii_lowercase();
        let role = match role.as_str() {
            "developer" => "system",
            "system" | "user" | "assistant" | "tool" => &role,
            _ => return Err(ResponseError::InvalidMessages),
        };
        if role == "tool" {
            let id = raw
                .get("tool_call_id")
                .or_else(|| raw.get("id"))
                .map_or("", source_id);
            if ["tool_call_id", "id"].iter().any(|key| {
                raw.get(key)
                    .is_some_and(|value| value.as_str() != Some(id) || id.is_empty())
            }) || raw.get("is_error").is_some_and(|v| !v.is_boolean())
                || raw.get("tool_calls").is_some()
            {
                return Err(ResponseError::InvalidMessages);
            }
            let link = if id.is_empty() && pending.len() == 1 {
                pending.drain().next().unwrap().1
            } else {
                pending.remove(id).ok_or(ResponseError::InvalidMessages)?
            };
            if raw.get("name").is_some_and(|name| *name != link.name) {
                return Err(ResponseError::InvalidMessages);
            }
            let result = tool_result(raw, id, link, endpoint, &mut observations)?;
            if endpoint.chat_completions() {
                rendered.push(result);
            } else {
                append(&mut rendered, role, vec![result], endpoint);
            }
            if pending.is_empty() {
                let images = std::mem::take(&mut observations).images;
                if images.is_empty() {
                    continue;
                }
                if endpoint.chat_completions() {
                    let mut row = json!({"role":"user"});
                    row["content"] = Value::Array(images);
                    rendered.push(row);
                } else {
                    append(&mut rendered, "user", images, endpoint);
                }
            }
            continue;
        }
        if !observations.images.is_empty() || !pending.is_empty() {
            return Err(ResponseError::InvalidMessages);
        }
        let mut blocks = content(&raw["content"], role, endpoint)?;
        let mut rows = Vec::new();
        if !raw["tool_calls"].is_null() {
            let calls = raw["tool_calls"]
                .as_array()
                .ok_or(ResponseError::InvalidMessages)?;
            for (index, call) in calls.iter().enumerate() {
                if role != "assistant" {
                    return Err(ResponseError::InvalidMessages);
                }
                let mut id = source_id(&call["id"]).to_owned();
                if id.is_empty() {
                    id = format!("call_{number}_{index}");
                }
                let (link, row) = tool_call(call, &id, &mut used, endpoint, (number, index))?;
                if pending.insert(id, link).is_some() {
                    return Err(ResponseError::InvalidMessages);
                }
                rows.push(row);
            }
        }
        if endpoint.chat_completions() {
            let mut message = json!({"role":role});
            message["content"] = chat_content(blocks);
            if !rows.is_empty() {
                message["tool_calls"] = Value::Array(rows);
            }
            rendered.push(message);
        } else if role == "system" {
            system.extend(
                blocks
                    .into_iter()
                    .filter_map(|part| part["text"].as_str().map(str::to_owned)),
            );
        } else {
            blocks.extend(rows);
            append(&mut rendered, role, blocks, endpoint);
        }
    }
    if !pending.is_empty() {
        return Err(ResponseError::InvalidMessages);
    }
    Ok((system.join("\n\n"), rendered))
}

impl AssistantTurn {
    pub(super) fn strip_replay(&mut self) {
        for call in &mut self.tool_calls {
            call.provider_replay.remove("google");
            if let Some(Value::Object(replay)) = call.provider_replay.get_mut("responses") {
                replay.remove("reasoning_items");
            }
        }
    }

    pub fn assistant_message(&self) -> Value {
        let mut message = json!({"role":"assistant","content":self.text.trim()});
        if !self.tool_calls.is_empty() {
            let rows = self.tool_calls.iter().map(|call| {
                let mut row = json!({
                    "id":call.id,"type":"function",
                    "function":{"name":call.tool,"arguments":Value::Object(call.args.clone()).to_string()}
                });
                for (key, value) in &call.provider_replay {
                    if key == "google" {
                        continue;
                    }
                    if key != "responses" {
                        row["provider_replay"][key] = value.clone();
                    } else if let Some(id) = value["item_id"].as_str() {
                        row["provider_replay"]["responses"] = json!({"item_id":id});
                    }
                }
                row
            }).collect();
            message["tool_calls"] = Value::Array(rows);
        }
        message
    }
}

impl ToolCall {
    pub fn result_message(&self, output: &str) -> Value {
        json!({"role":"tool","tool_call_id":self.id,"content":output})
    }
}

type Fingerprint = [u8; 32];

#[derive(Default)]
struct Continuation {
    scope: Option<Value>,
    prefix: Option<(usize, Fingerprint)>,
    google: Option<google::Ledger>,
    items: BTreeMap<usize, Vec<Value>>,
    seen: HashMap<Fingerprint, Fingerprint>,
    bytes: usize,
}

pub struct ResponsesReplay(Arc<Mutex<Option<Continuation>>>);

impl Default for ResponsesReplay {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Some(Continuation::default()))))
    }
}

pub(super) struct PendingReplay {
    target: Arc<Mutex<Option<Continuation>>>,
    state: Continuation,
    digest: Sha256,
    messages: usize,
    calls: usize,
}

fn extend(digest: &mut Sha256, row: &Value) -> Result<(), ResponseError> {
    serde_json::to_writer(&mut *digest, row).map_err(|_| ResponseError::InvalidMessages)?;
    digest.update([0]);
    Ok(())
}

impl ResponsesReplay {
    pub(super) fn prepare(
        &self,
        profile: &ChatProfile,
        history: &[Value],
        payload: &Value,
    ) -> Result<Option<PendingReplay>, ResponseError> {
        if profile.builtin == Some(crate::credentials::subscription::google::PROVIDER) {
            if profile.endpoint() != Endpoint::Gemini {
                return Err(ResponseError::Configuration);
            }
            let scope = profile.google_scope().ok_or(ResponseError::Configuration)?;
            return self.bind_google(scope, history, payload).map(Some);
        }
        if profile.builtin != Some(CODEX) {
            let state = self.0.lock().map_err(|_| ResponseError::Configuration)?;
            return if state.as_ref().is_some_and(|s| s.scope.is_none()) {
                Ok(None)
            } else {
                Err(ResponseError::Configuration)
            };
        }
        if profile.endpoint() != Endpoint::Responses
            || profile.url != CODEX_RESPONSES
            || profile
                .grant
                .as_ref()
                .and_then(|grant| grant.principal.as_deref())
                .is_none_or(|id| id.trim().is_empty())
        {
            return Err(ResponseError::Configuration);
        }
        let chat = profile
            .headers
            .get("session_id")
            .and_then(|v| v.to_str().ok())
            .filter(|id| !id.is_empty())
            .ok_or(ResponseError::Configuration)?;
        let scope = json!([profile.projection_route(CODEX, ""), chat]);
        self.bind(scope, history, payload).map(Some)
    }

    fn stage(&self, scope: Value, history: &[Value]) -> Result<PendingReplay, ResponseError> {
        let mut state = self
            .0
            .lock()
            .map_err(|_| ResponseError::Configuration)?
            .take()
            .ok_or(ResponseError::Configuration)?;
        if state.scope.as_ref().is_some_and(|prior| prior != &scope) {
            return Err(ResponseError::Configuration);
        }
        state.scope = Some(scope);
        let mut digest = Sha256::new();
        let mut rows = history.iter();
        if let Some((count, expected)) = state.prefix {
            if history.len() <= count {
                return Err(ResponseError::InvalidMessages);
            }
            for row in rows.by_ref().take(count) {
                extend(&mut digest, row)?;
            }
            if Fingerprint::from(digest.clone().finalize()) != expected {
                return Err(ResponseError::InvalidMessages);
            }
        }
        for row in rows {
            extend(&mut digest, row)?;
        }
        Ok(PendingReplay {
            target: self.0.clone(),
            state,
            digest,
            messages: history.len(),
            calls: 0,
        })
    }

    fn bind(
        &self,
        scope: Value,
        history: &[Value],
        payload: &Value,
    ) -> Result<PendingReplay, ResponseError> {
        let mut pending = self.stage(scope, history)?;
        let input = payload["input"]
            .as_array()
            .ok_or(ResponseError::InvalidMessages)?;
        let calls = input
            .iter()
            .filter(|row| row["type"] == "function_call")
            .count();
        if pending.state.google.is_some()
            || pending
                .state
                .items
                .last_key_value()
                .is_some_and(|(index, _)| *index >= calls)
        {
            return Err(ResponseError::InvalidMessages);
        }
        pending.calls = calls;
        Ok(pending)
    }
}

impl PendingReplay {
    pub(super) fn apply(&self, payload: &mut Value) -> Result<(), ResponseError> {
        if let Some(google) = &self.state.google {
            return google.apply(payload);
        }
        if self.state.items.is_empty() {
            return Ok(());
        }
        let input = payload["input"]
            .as_array_mut()
            .ok_or(ResponseError::InvalidMessages)?;
        let mut index = 0;
        for row in std::mem::take(input) {
            if row["type"] == "function_call" {
                if let Some(items) = self.state.items.get(&index) {
                    input.extend_from_slice(items);
                }
                index += 1;
            }
            input.push(row);
        }
        if index != self.calls {
            return Err(ResponseError::InvalidMessages);
        }
        Ok(())
    }

    pub(super) fn record(mut self, turn: &mut AssistantTurn) -> Result<(), ResponseError> {
        if !matches!(turn.disposition, Disposition::Tools | Disposition::Stop) {
            turn.strip_replay();
            return Ok(());
        }
        if let Some(google) = &mut self.state.google {
            google.record(turn)?;
        }
        extend(&mut self.digest, &turn.assistant_message())?;
        self.state.prefix = Some((self.messages + 1, self.digest.finalize().into()));
        for (offset, call) in turn.tool_calls.iter_mut().enumerate() {
            let Some(Value::Array(items)) = call
                .provider_replay
                .get_mut("responses")
                .and_then(Value::as_object_mut)
                .and_then(|replay| replay.remove("reasoning_items"))
            else {
                continue;
            };
            for item in items {
                self.state.retain(self.calls + offset, item)?;
            }
        }
        *self
            .target
            .lock()
            .map_err(|_| ResponseError::Configuration)? = Some(self.state);
        Ok(())
    }
}

impl Continuation {
    fn retain(&mut self, call: usize, item: Value) -> Result<(), ResponseError> {
        let invalid = ResponseError::Stream(super::StreamError::MalformedToolStream);
        let encrypted = item["encrypted_content"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(invalid)?;
        let id = item["id"].as_str();
        if item["type"] != "reasoning"
            || item.as_object().is_none_or(|obj| {
                obj.keys()
                    .any(|key| !matches!(key.as_str(), "id" | "type" | "encrypted_content"))
            })
        {
            return Err(invalid);
        }
        let fingerprint = Fingerprint::from(Sha256::digest(encrypted));
        let key = id
            .map(|s| Fingerprint::from(Sha256::digest(s)))
            .unwrap_or(fingerprint);
        if let Some(prior) = self.seen.get(&key) {
            return if *prior == fingerprint {
                Ok(())
            } else {
                Err(invalid)
            };
        }
        self.bytes = self
            .bytes
            .saturating_add(encrypted.len() + id.map_or(0, str::len));
        if self.bytes > super::MAX_FRAME_CHARS * 4 || self.seen.len() >= 4096 {
            return Err(ResponseError::Stream(super::StreamError::OversizedEvent));
        }
        self.seen.insert(key, fingerprint);
        self.items.entry(call).or_default().push(item);
        Ok(())
    }
}

#[cfg(test)]
mod replay_tests {
    use super::*;
    use crate::models::{read_chat_response, response, ChatStream, Usage};
    use std::future::pending;
    use tokio::sync::{mpsc, watch};

    fn frame(index: u64, item: &Value) -> Value {
        json!({"type":"response.output_item.done","output_index":index,"item":item})
    }

    fn reasoning(id: &str, blob: &str) -> Value {
        json!({"id":id,"type":"reasoning","encrypted_content":blob,
            "content":[{"type":"reasoning_text","text":"NEVER_RAW"}],
            "summary":[{"type":"summary_text","text":"shown-only"}]})
    }

    fn tool(id: &str) -> Value {
        json!({"type":"function_call","id":format!("fc_{id}"),"call_id":id,
            "name":"ipython","arguments":"{\"code\":\"pass\"}"})
    }

    fn complete(output: &[Value]) -> Value {
        json!({"type":"response.completed","response":{"status":"completed","output":output}})
    }

    fn wire(events: &[Value]) -> String {
        events
            .iter()
            .map(|row| format!("data: {row}\n\n"))
            .collect()
    }

    fn response_body(body: &str) -> reqwest::Response {
        axum::http::Response::new(reqwest::Body::from(body.to_owned())).into()
    }

    fn payload(history: &[Value]) -> Value {
        json!({"input":render(history,Endpoint::Responses).unwrap().1})
    }

    fn turn(rows: &[Value]) -> AssistantTurn {
        let mut stream = ChatStream::for_endpoint(Endpoint::Responses);
        stream.tools.capture_replay = true;
        stream
            .feed(wire(&[complete(rows)]).as_bytes(), |_| {})
            .unwrap();
        let completion = stream.finish(|_| {}).unwrap();
        AssistantTurn {
            text: String::new(),
            thinking: String::new(),
            tool_calls: completion.calls,
            disposition: completion.disposition,
            usage: Usage::default(),
        }
    }

    fn append(history: &mut Vec<Value>, turn: &AssistantTurn) {
        history.push(turn.assistant_message());
        for call in turn.tool_calls.iter().rev() {
            history.push(call.result_message("ok"));
        }
    }

    #[tokio::test]
    async fn only_the_private_request_replays_validated_items_once_in_output_order() {
        let mut history = vec![json!({"role":"user","content":"begin"})];
        let scope = json!([CODEX, "model", "principal", "chat"]);
        let replay = ResponsesReplay::default();
        let first = replay
            .bind(scope.clone(), &history, &payload(&history))
            .unwrap();
        let one = reasoning("rs1", "OPAQUE_1");
        let two = reasoning("rs2", "OPAQUE_2");
        let body = wire(&[
            frame(3, &tool("b")),
            frame(1, &tool("a")),
            frame(0, &one),
            frame(0, &one),
            complete(&[one, tool("a"), two, tool("b")]),
        ]);
        let (send, mut receive) = mpsc::channel(32);
        let (receipt, seen) = watch::channel(json!({}));
        let mut result = response::read_observed(
            response_body(&body),
            Endpoint::Responses,
            send,
            pending(),
            receipt,
        )
        .await
        .unwrap();
        let private = &result.tool_calls[0].provider_replay["responses"]["reasoning_items"];
        assert_eq!(
            private,
            &json!([{"type":"reasoning","id":"rs1","encrypted_content":"OPAQUE_1"}])
        );
        assert_eq!(
            result.tool_calls[1].provider_replay["responses"]["reasoning_items"][0]["id"],
            "rs2"
        );
        let mut observed = format!(
            "{result:?}{}{}{}",
            serde_json::to_string(&result).unwrap(),
            result.assistant_message(),
            *seen.borrow()
        );
        while let Some(event) = receive.recv().await {
            observed.push_str(&format!("{event:?}"));
        }
        assert!(!observed.contains("OPAQUE") && !observed.contains("NEVER_RAW"));
        assert!(observed.contains("shown-only"));
        first.record(&mut result).unwrap();
        assert_eq!(
            result.tool_calls[0].provider_replay["responses"],
            json!({"item_id":"fc_a"})
        );
        append(&mut history, &result);
        let mut next = payload(&history);
        assert!(!next.to_string().contains("OPAQUE"));
        let second = replay.bind(scope.clone(), &history, &next).unwrap();
        second.apply(&mut next).unwrap();
        assert_eq!(
            next["input"][1],
            json!({"type":"reasoning","id":"rs1","encrypted_content":"OPAQUE_1"})
        );
        assert_eq!(next["input"][2]["id"], "fc_a");
        assert_eq!(
            next["input"][3],
            json!({"type":"reasoning","id":"rs2","encrypted_content":"OPAQUE_2"})
        );
        assert_eq!(next["input"][4]["id"], "fc_b");
        assert_eq!(next["input"][5]["call_id"], "b");
        assert_eq!(next["input"][6]["call_id"], "a");
        assert!(!next.to_string().contains("shown-only"));
        assert!(!next.to_string().contains("NEVER_RAW"));
        let mut again = turn(&[reasoning("rs1", "OPAQUE_1"), tool("c")]);
        second.record(&mut again).unwrap();
        append(&mut history, &again);
        let mut next = payload(&history);
        let third = replay.bind(scope, &history, &next).unwrap();
        third.apply(&mut next).unwrap();
        assert_eq!(next.to_string().matches("OPAQUE_1").count(), 1);
        assert_eq!(next.to_string().matches("OPAQUE_2").count(), 1);
        let mut conflict = turn(&[reasoning("rs1", "OTHER"), tool("d")]);
        assert!(third.record(&mut conflict).is_err());
    }

    #[tokio::test]
    async fn public_decoders_exclude_opaque_items_and_unbound_assistant_history() {
        let body = wire(&[complete(&[reasoning("rs", "OPAQUE"), tool("a")])]);
        let (send, _receive) = mpsc::channel(16);
        let result = read_chat_response(response_body(&body), Endpoint::Responses, send, pending())
            .await
            .unwrap();
        assert_eq!(
            result.tool_calls[0].provider_replay["responses"],
            json!({"item_id":"fc_a"})
        );
        let mut stream = ChatStream::for_endpoint(Endpoint::Responses);
        stream.feed(body.as_bytes(), |_| {}).unwrap();
        let result = stream.finish(|_| {}).unwrap();
        assert_eq!(
            result.calls[0].provider_replay["responses"],
            json!({"item_id":"fc_a"})
        );
        assert_eq!(
            ResponseError::SecretEgress.to_string(),
            "A possible secret was found. Start a new chat without it or switch to a local model."
        );
    }

    #[test]
    fn changed_principal_model_chat_or_history_cannot_borrow_a_continuation() {
        let scope = json!([CODEX, "model", "principal", "chat"]);
        for change in ["account", "model", "chat", "prompt", "call", "provider"] {
            let mut history = vec![json!({"role":"user","content":"begin"})];
            let replay = ResponsesReplay::default();
            let first = replay
                .bind(scope.clone(), &history, &payload(&history))
                .unwrap();
            assert!(replay
                .bind(scope.clone(), &history, &payload(&history))
                .is_err());
            let mut response = turn(&[reasoning("rs", "OPAQUE"), tool("a")]);
            first.record(&mut response).unwrap();
            append(&mut history, &response);
            let mut changed = scope.clone();
            match change {
                "account" => changed[2] = json!("other"),
                "model" => changed[1] = json!("other"),
                "chat" => changed[3] = json!("other"),
                "prompt" => history[0]["content"] = json!("different"),
                "call" => {
                    history[1]["tool_calls"][0]["function"]["arguments"] =
                        json!("{\"code\":\"other\"}")
                }
                _ => {
                    let other = ChatProfile::responses("http://127.0.0.1:3210", "other").unwrap();
                    assert!(replay
                        .prepare(&other, &history, &payload(&history))
                        .is_err());
                    continue;
                }
            }
            assert!(replay.bind(changed, &history, &payload(&history)).is_err());
            let mut fresh = payload(&history);
            ResponsesReplay::default()
                .bind(scope.clone(), &history, &fresh)
                .unwrap()
                .apply(&mut fresh)
                .unwrap();
            assert!(!fresh.to_string().contains("OPAQUE"));
        }
    }
}

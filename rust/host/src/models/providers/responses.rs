use super::{
    activity, json, text, usage, ChatEvent, Delta, Disposition, Map, StreamError, ToolCall,
    ToolCalls, Value,
};
use crate::models::{parse_json, MAX_FRAME_CHARS};
use std::collections::{BTreeMap, HashMap};

const BAD: StreamError = StreamError::MalformedToolStream;
const MAX_ITEMS: usize = 4096;
const MAX_ID_BYTES: usize = 4096;

fn optional_id(value: &Value, key: &str) -> Result<Option<String>, StreamError> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if text.len() > MAX_ID_BYTES => Err(StreamError::OversizedEvent),
        Some(Value::String(text)) if !text.trim().is_empty() => Ok(Some(text.clone())),
        _ => Err(BAD),
    }
}

fn bind(slot: &mut Option<String>, next: Option<String>) -> Result<(), StreamError> {
    if let Some(value) = next {
        if slot.as_ref().is_some_and(|old| old != &value) {
            return Err(BAD);
        }
        *slot = Some(value);
    }
    Ok(())
}

fn args(value: &Value) -> Result<Map<String, Value>, StreamError> {
    match value {
        Value::Object(map) => Ok(map.clone()),
        Value::String(s) => match parse_json(s) {
            Some(Value::Object(map)) => Ok(map),
            _ => Err(BAD),
        },
        _ => Err(BAD),
    }
}

#[derive(Default)]
struct Pending {
    call_id: Option<String>,
    item_id: Option<String>,
    name: Option<String>,
    raw: String,
    arguments: Option<Map<String, Value>>,
    done: bool,
}

impl Pending {
    fn update(&mut self, kind: &str, item: &Value) -> Result<(), StreamError> {
        match kind {
            "response.function_call_arguments.delta" => {
                if self.done || self.arguments.is_some() {
                    return Err(BAD);
                }
                self.raw.push_str(item["delta"].as_str().ok_or(BAD)?);
            }
            "response.output_item.added" => {
                if self.done {
                    return Err(BAD);
                }
                if let Some(value) = item.get("arguments") {
                    if value != "" {
                        self.snapshot(value)?;
                    }
                }
            }
            "response.function_call_arguments.done" => self.snapshot(&item["arguments"])?,
            "response.output_item.done" | "response.completed" => {
                if item
                    .get("status")
                    .is_some_and(|status| status != "completed")
                {
                    return Err(BAD);
                }
                self.snapshot(&item["arguments"])?;
                if self.name.is_none() || (self.call_id.is_none() && self.item_id.is_none()) {
                    return Err(BAD);
                }
                self.done = true;
            }
            _ => return Err(BAD),
        }
        Ok(())
    }

    fn snapshot(&mut self, value: &Value) -> Result<(), StreamError> {
        let parsed = args(value)?;
        if self.arguments.as_ref().is_some_and(|old| old != &parsed) {
            return Err(BAD);
        }
        if !self.raw.is_empty() && args(&Value::String(std::mem::take(&mut self.raw)))? != parsed {
            return Err(BAD);
        }
        self.arguments = Some(parsed);
        Ok(())
    }

    fn complete(self) -> Result<ToolCall, StreamError> {
        if !self.done {
            return Err(BAD);
        }
        let mut replay = Map::new();
        if let Some(id) = self.item_id.as_ref() {
            replay.insert("responses".into(), json!({"item_id":id}));
        }
        Ok(ToolCall {
            id: self.call_id.or(self.item_id).ok_or(BAD)?,
            tool: self.name.ok_or(BAD)?,
            args: self.arguments.ok_or(BAD)?,
            argument_error: None,
            provider_replay: replay,
        })
    }
}

#[derive(Default)]
struct Piece {
    text: String,
    last_sequence: Option<u64>,
}

#[derive(Default)]
pub(super) struct Responses {
    pub(super) finish: Option<Disposition>,
    response_id: Option<String>,
    items: HashMap<String, u64>,
    calls: HashMap<String, u64>,
    pending: BTreeMap<u64, Pending>,
    pieces: HashMap<(bool, u64, u64), Piece>,
    retained: usize,
}

impl Responses {
    fn position(
        &mut self,
        outer: &Value,
        item: &Value,
        index: Option<u64>,
        call: Option<&str>,
    ) -> Result<u64, StreamError> {
        let mut id = optional_id(outer, "item_id")?;
        if item
            .get("type")
            .is_some_and(|kind| kind == "function_call" || kind == "message" || kind == "reasoning")
        {
            bind(&mut id, optional_id(item, "id")?)?;
        }
        let explicit = outer
            .get("output_index")
            .map(|i| i.as_u64().ok_or(BAD))
            .transpose()?;
        let key = id.as_ref().and_then(|key| self.items.get(key).copied());
        let linked = call.and_then(|key| self.calls.get(key).copied());
        let mut position = None;
        for value in [explicit, index, key, linked].into_iter().flatten() {
            if position.is_some_and(|old| old != value) {
                return Err(BAD);
            }
            position = Some(value);
        }
        let slot = position.unwrap_or_else(|| {
            if item["type"] == "function_call" {
                self.pending
                    .last_key_value()
                    .map_or(0, |(i, _)| i.saturating_add(1))
            } else {
                0
            }
        });
        if let Some(id) = id {
            self.items.insert(id, slot);
        }
        if self.items.len() > MAX_ITEMS {
            return Err(StreamError::OversizedEvent);
        }
        Ok(slot)
    }

    fn function(
        &mut self,
        kind: &str,
        outer: &Value,
        item: &Value,
        index: Option<u64>,
        emit: &mut impl FnMut(ChatEvent),
    ) -> Result<(), StreamError> {
        let call_id = optional_id(item, "call_id")?;
        let slot = self.position(outer, item, index, call_id.as_deref())?;
        if let Some(id) = call_id.as_ref() {
            self.calls.insert(id.clone(), slot);
        }
        if !self.pending.contains_key(&slot) {
            if self.pending.len() >= 1024 {
                return Err(StreamError::OversizedEvent);
            }
            activity(emit);
        }
        let pending = self.pending.entry(slot).or_default();
        bind(&mut pending.call_id, call_id)?;
        bind(&mut pending.item_id, optional_id(outer, "item_id")?)?;
        if item["type"] == "function_call" {
            bind(&mut pending.item_id, optional_id(item, "id")?)?;
        }
        bind(&mut pending.name, optional_id(item, "name")?)?;
        pending.update(kind, item)
    }

    fn piece(
        &mut self,
        key: (bool, u64, u64),
        value: &Value,
        delta: bool,
        sequence: Option<u64>,
        emit: &mut impl FnMut(ChatEvent),
    ) -> Result<(), StreamError> {
        let chunk = value.as_str().ok_or(StreamError::MalformedEvent)?;
        if self.pieces.len() >= MAX_ITEMS && !self.pieces.contains_key(&key) {
            return Err(StreamError::OversizedEvent);
        }
        let piece = self.pieces.entry(key).or_default();
        if delta {
            if let Some(sequence) = sequence {
                if piece.last_sequence.is_some_and(|last| last >= sequence) {
                    return Ok(());
                }
                piece.last_sequence = Some(sequence);
            }
        }
        let new = if delta {
            chunk
        } else if let Some(suffix) = chunk.strip_prefix(&piece.text) {
            suffix
        } else if piece.text.starts_with(chunk) {
            return Ok(());
        } else {
            return Err(StreamError::MalformedEvent);
        };
        if new.is_empty() {
            return Ok(());
        }
        self.retained = self.retained.saturating_add(new.len());
        if self.retained > MAX_FRAME_CHARS * 4 {
            return Err(StreamError::OversizedEvent);
        }
        piece.text.push_str(new);
        if key.0 {
            emit(ChatEvent {
                metadata: Value::Null,
                delta: Some(Delta {
                    reasoning_details: json!([{"type":"reasoning.summary","summary":new}]),
                    ..Delta::default()
                }),
            });
        } else {
            text(&json!(new), false, emit)?;
        }
        Ok(())
    }

    fn item(
        &mut self,
        kind: &str,
        outer: &Value,
        item: &Value,
        index: Option<u64>,
        emit: &mut impl FnMut(ChatEvent),
    ) -> Result<(), StreamError> {
        let summary = match item["type"].as_str() {
            Some("function_call") => return self.function(kind, outer, item, index, emit),
            Some("reasoning") => true,
            Some("message") => false,
            _ => return Err(StreamError::MalformedEvent),
        };
        let slot = self.position(outer, item, index, None)?;
        let key = if summary { "summary" } else { "content" };
        let Some(parts) = item.get(key) else {
            return Ok(());
        };
        for (idx, part) in parts
            .as_array()
            .ok_or(StreamError::MalformedEvent)?
            .iter()
            .enumerate()
        {
            if (summary && part["type"] == "summary_text")
                || (!summary && part["type"] == "output_text")
            {
                self.piece(
                    (summary, slot, idx as u64),
                    &part["text"],
                    false,
                    None,
                    emit,
                )?;
            }
        }
        Ok(())
    }

    pub(super) fn receive(
        &mut self,
        frame: Value,
        bytes: usize,
        tools: &mut ToolCalls,
        emit: &mut impl FnMut(ChatEvent),
    ) -> Result<(), StreamError> {
        let kind = frame["type"].as_str().ok_or(StreamError::MalformedEvent)?;
        let response = &frame["response"];
        bind(&mut self.response_id, optional_id(response, "id")?)?;
        if !response["error"].is_null() {
            return Err(StreamError::ProviderError);
        }
        usage(&frame["usage"], emit)?;
        match kind {
            "response.output_text.delta"
            | "response.output_text.done"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_summary_text.done"
            | "response.reasoning_summary_part.added"
            | "response.reasoning_summary_part.done" => {
                let summary = kind.contains("summary");
                let slot = self.position(&frame, &frame, None, None)?;
                let idx = frame[if summary {
                    "summary_index"
                } else {
                    "content_index"
                }]
                .as_u64()
                .unwrap_or(0);
                let delta = kind.ends_with("delta");
                let raw = if kind.contains("_part.") {
                    if frame["part"]["type"] != "summary_text" {
                        return Ok(());
                    }
                    &frame["part"]["text"]
                } else if delta && frame["delta"].is_string() {
                    &frame["delta"]
                } else {
                    &frame["text"]
                };
                self.piece(
                    (summary, slot, idx),
                    raw,
                    delta,
                    frame["sequence_number"].as_u64(),
                    emit,
                )
            }
            "response.reasoning.delta" | "response.reasoning_text.delta" => {
                text(&frame["delta"], true, emit)
            }
            "response.output_item.added" | "response.output_item.done" => {
                if frame["item"]["type"] == "function_call" {
                    tools.reserve(bytes, 1)?;
                }
                self.item(kind, &frame, &frame["item"], None, emit)
            }
            "response.function_call_arguments.delta" | "response.function_call_arguments.done" => {
                tools.reserve(bytes, 1)?;
                self.function(kind, &frame, &frame, None, emit)
            }
            "response.completed" => {
                if !response.is_object() || response.get("status").is_some_and(|v| v != "completed")
                {
                    return Err(StreamError::MalformedEvent);
                }
                if let Some(output) = response.get("output") {
                    let rows = output.as_array().ok_or(StreamError::MalformedEvent)?;
                    if rows.len() > MAX_ITEMS {
                        return Err(StreamError::OversizedEvent);
                    }
                    for &index in self.pending.keys() {
                        let slot = usize::try_from(index).map_err(|_| BAD)?;
                        if rows
                            .get(slot)
                            .is_none_or(|row| row["type"] != "function_call")
                        {
                            return Err(BAD);
                        }
                    }
                    if rows.iter().any(|row| row["type"] == "function_call") {
                        tools.reserve(bytes, 1)?;
                    }
                    for (index, item) in rows.iter().enumerate() {
                        self.item(kind, &frame, item, Some(index as u64), emit)?;
                    }
                }
                for (index, slot) in std::mem::take(&mut self.pending) {
                    tools.start(index, slot.complete()?, 0)?;
                }
                self.finish = Some(Disposition::Stop);
                usage(&response["usage"], emit)
            }
            "response.incomplete" => {
                self.finish = Some(Disposition::Truncated);
                usage(&response["usage"], emit)
            }
            "response.cancelled" | "response.canceled" => {
                self.finish = Some(Disposition::Aborted);
                Ok(())
            }
            "response.failed" | "error" => Err(StreamError::ProviderError),
            "response.created"
            | "response.in_progress"
            | "response.queued"
            | "response.content_part.added"
            | "response.content_part.done"
            | "response.reasoning_text.done"
            | "response.output_text.annotation.added"
            | "response.refusal.delta"
            | "response.refusal.done" => Ok(()),
            _ => Err(StreamError::MalformedEvent),
        }
    }
}

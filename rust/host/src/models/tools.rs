use super::{parse_json, StreamError};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet};

const MAX_TOOL_BYTES: usize = 16 * 1024 * 1024;
const MAX_TOOL_SLOTS: usize = 1024;
const MAX_TOOL_FRAGMENTS: usize = 65536;

#[derive(Serialize)]
pub struct ToolCall {
    pub id: String,
    pub tool: String,
    pub args: Map<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub argument_error: Option<&'static str>,
    #[serde(skip)]
    pub provider_replay: Map<String, Value>,
}

impl std::fmt::Debug for ToolCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolCall")
            .field("id", &self.id)
            .field("tool", &self.tool)
            .field("argument_error", &self.argument_error)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Slot {
    id: String,
    name: String,
    arguments: String,
    snapshot: Option<Value>,
    replay: Map<String, Value>,
}

#[derive(Default)]
pub(super) struct ToolCalls {
    pub(super) capture_replay: bool,
    slots: BTreeMap<u64, Slot>,
    bytes: usize,
    count: usize,
}

impl ToolCalls {
    pub(super) fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub(super) fn reserve(
        &mut self,
        wire_bytes: usize,
        fragments: usize,
    ) -> Result<(), StreamError> {
        self.bytes = self.bytes.saturating_add(wire_bytes);
        self.count = self.count.saturating_add(fragments);
        if self.bytes > MAX_TOOL_BYTES || self.count > MAX_TOOL_FRAGMENTS {
            return Err(StreamError::OversizedEvent);
        }
        Ok(())
    }

    pub(super) fn start(
        &mut self,
        index: u64,
        call: ToolCall,
        wire_bytes: usize,
    ) -> Result<(), StreamError> {
        self.reserve(wire_bytes, 1)?;
        if self.slots.len() >= MAX_TOOL_SLOTS {
            return Err(StreamError::OversizedEvent);
        }
        if self.slots.contains_key(&index) {
            return Err(StreamError::MalformedToolStream);
        }
        self.slots.insert(
            index,
            Slot {
                id: call.id,
                name: call.tool,
                snapshot: Some(Value::Object(call.args)),
                replay: call.provider_replay,
                arguments: String::new(),
            },
        );
        Ok(())
    }

    pub(super) fn append(
        &mut self,
        index: u64,
        fragment: &str,
        wire_bytes: usize,
    ) -> Result<(), StreamError> {
        self.reserve(wire_bytes, 1)?;
        let slot = self
            .slots
            .get_mut(&index)
            .ok_or(StreamError::MalformedToolStream)?;
        if slot
            .snapshot
            .as_ref()
            .and_then(Value::as_object)
            .is_some_and(|map| !map.is_empty())
        {
            return Err(StreamError::MalformedToolStream);
        }
        slot.arguments.push_str(fragment);
        Ok(())
    }

    pub(super) fn push(&mut self, raw: &Value, wire_bytes: usize) -> Result<(), StreamError> {
        let calls = raw.as_array().ok_or(StreamError::MalformedToolStream)?;
        self.reserve(wire_bytes, calls.len())?;
        for call in calls {
            if !call.is_object()
                || call
                    .get("function")
                    .is_some_and(|value| !value.is_null() && !value.is_object())
                || call
                    .get("id")
                    .is_some_and(|value| !value.is_null() && !value.is_string())
                || call["function"]
                    .get("name")
                    .is_some_and(|value| !value.is_null() && !value.is_string())
            {
                return Err(StreamError::MalformedToolStream);
            }
            let index = match call.get("index") {
                None | Some(Value::Null) => 0,
                Some(Value::String(value)) => value
                    .trim()
                    .parse()
                    .map_err(|_| StreamError::MalformedToolStream)?,
                Some(value) => value.as_u64().ok_or(StreamError::MalformedToolStream)?,
            };
            if !self.slots.contains_key(&index) && self.slots.len() >= MAX_TOOL_SLOTS {
                return Err(StreamError::OversizedEvent);
            }
            let slot = self.slots.entry(index).or_default();
            if let Some(id) = call
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                if !slot.id.is_empty() && slot.id != id {
                    return Err(StreamError::MalformedToolStream);
                }
                slot.id = id.to_owned();
            }
            if let Some(replay) = call.get("provider_replay").and_then(Value::as_object) {
                slot.replay.extend(
                    replay
                        .iter()
                        .filter(|(key, _)| key.as_str() != "responses")
                        .map(|(key, value)| (key.clone(), value.clone())),
                );
            }
            let function = &call["function"];
            if let Some(name) = function
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                if name.starts_with(&slot.name) {
                    slot.name = name.to_owned();
                } else if !name.contains(&slot.name) {
                    slot.name.push_str(name);
                }
            }
            match function.get("arguments") {
                Some(Value::String(fragment)) => slot.arguments.push_str(fragment),
                Some(value @ (Value::Object(_) | Value::Array(_))) => {
                    slot.arguments.clear();
                    slot.snapshot = Some(value.clone());
                }
                Some(Value::Null) | None => (),
                _ => return Err(StreamError::MalformedToolStream),
            }
        }
        Ok(())
    }

    pub(super) fn complete(self) -> Result<Vec<ToolCall>, StreamError> {
        let mut ids = HashSet::new();
        self.slots
            .into_iter()
            .map(|(index, slot)| {
                let tool = slot.name.trim().to_owned();
                let id = if slot.id.is_empty() {
                    format!("call_{index}")
                } else {
                    slot.id
                };
                if tool.is_empty() || id.trim().is_empty() || !ids.insert(id.trim().to_owned()) {
                    return Err(StreamError::MalformedToolStream);
                }
                let (args, argument_error) = match arguments(slot.snapshot, slot.arguments.trim()) {
                    Ok(args) => (args, None),
                    Err(error) => (Map::new(), Some(error)),
                };
                Ok(ToolCall {
                    id,
                    tool,
                    args,
                    argument_error,
                    provider_replay: slot.replay,
                })
            })
            .collect()
    }
}

fn arguments(snapshot: Option<Value>, text: &str) -> Result<Map<String, Value>, &'static str> {
    let parsed = if text.is_empty() {
        Some(Value::Object(Map::new()))
    } else {
        parse_json(text)
    };
    match snapshot {
        Some(Value::Object(map)) if !map.is_empty() => {
            if !text.is_empty() && matches!(parsed, Some(Value::Object(other)) if other != map) {
                return Err("conflicting structured and streamed tool arguments");
            }
            Ok(map)
        }
        Some(Value::Array(values)) if !values.is_empty() || text.is_empty() => {
            Err("tool arguments must be one JSON object")
        }
        _ => match parsed {
            Some(Value::Object(map)) => Ok(map),
            Some(_) => Err("tool arguments must be one JSON object"),
            None => {
                Err("malformed tool arguments; send one complete JSON object with finite numbers")
            }
        },
    }
}

impl ToolCall {
    pub fn valid_ipython(&self) -> bool {
        self.argument_error.is_none()
            && self.tool == "ipython"
            && self
                .args
                .iter()
                .all(|(key, value)| match (key.as_str(), value.as_str()) {
                    ("category", Some(_)) => true,
                    ("code", Some(code)) => code.chars().count() <= 200_000,
                    _ => false,
                })
            && self
                .args
                .values()
                .filter_map(Value::as_str)
                .any(|s| !s.trim().is_empty())
    }
}

use super::{
    activity, json, text, usage, ChatEvent, Delta, Disposition, Map, StreamError, ToolCall,
    ToolCalls, Value,
};
use crate::models::{parse_json, MAX_FRAME_CHARS};
use std::collections::{BTreeMap, HashMap};

const BAD: StreamError = StreamError::MalformedToolStream;
const MAX_ITEMS: usize = 4096;
const MAX_ID_BYTES: usize = 4096;
const MAX_OUTPUT: usize = MAX_FRAME_CHARS * 4;

fn charge(total: &mut usize, bytes: usize, limit: usize) -> Result<(), StreamError> {
    *total = total.saturating_add(bytes);
    if *total > limit {
        return Err(StreamError::OversizedEvent);
    }
    Ok(())
}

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
    bytes: usize,
    last_delta: Option<(u64, usize)>,
    done: bool,
}

impl Pending {
    fn update(&mut self, kind: &str, item: &Value) -> Result<(), StreamError> {
        match kind {
            "response.function_call_arguments.delta" => {
                if self.done || self.arguments.is_some() {
                    return Err(BAD);
                }
                let delta = item["delta"].as_str().ok_or(BAD)?;
                if let Some(seq) = item.get("sequence_number") {
                    let seq = seq.as_u64().ok_or(BAD)?;
                    if let Some((prior, start)) = self.last_delta {
                        if seq == prior && self.raw[start..] == *delta {
                            return Ok(());
                        }
                        if seq <= prior {
                            return Err(BAD);
                        }
                    }
                    self.last_delta = Some((seq, self.raw.len()));
                }
                self.bytes += delta.len();
                self.raw.push_str(delta);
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
        self.bytes = self.bytes.max(
            value
                .as_str()
                .map_or_else(|| value.to_string().len(), str::len),
        );
        if self.arguments.as_ref().is_some_and(|old| old != &parsed) {
            return Err(BAD);
        }
        if !self.raw.is_empty() && args(&Value::String(std::mem::take(&mut self.raw)))? != parsed {
            return Err(BAD);
        }
        self.arguments = Some(parsed);
        Ok(())
    }

    fn complete(self, reasoning: Vec<Value>) -> Result<ToolCall, StreamError> {
        if !self.done {
            return Err(BAD);
        }
        let mut replay = Map::new();
        let mut responses = Map::new();
        if let Some(id) = self.item_id.as_ref() {
            responses.insert("item_id".into(), id.clone().into());
        }
        if !reasoning.is_empty() {
            responses.insert("reasoning_items".into(), Value::Array(reasoning));
        }
        if !responses.is_empty() {
            replay.insert("responses".into(), Value::Object(responses));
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

// A reasoning item may contain both a visible passage and its summary at
// the same index. Reconcile snapshots within each stream independently.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Part {
    Answer,
    Reasoning,
    Summary,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Kind {
    Function,
    Message,
    Reasoning,
}

struct Output {
    kind: Kind,
    id: Option<String>,
    encrypted: Option<String>,
}

impl Output {
    fn replay(self) -> Option<Value> {
        let mut row = Map::new();
        row.insert("encrypted_content".into(), self.encrypted?.into());
        row.insert("type".into(), "reasoning".into());
        if let Some(id) = self.id {
            row.insert("id".into(), id.into());
        }
        Some(Value::Object(row))
    }
}

#[derive(Default)]
pub(super) struct Responses {
    pub(super) finish: Option<Disposition>,
    response_id: Option<String>,
    items: HashMap<String, u64>,
    output: BTreeMap<u64, Output>,
    calls: HashMap<String, u64>,
    pending: BTreeMap<u64, Pending>,
    pieces: HashMap<(Part, u64, u64), Piece>,
    retained: usize,
    received: usize,
}

impl Responses {
    fn position(
        &mut self,
        outer: &Value,
        item: &Value,
        index: Option<u64>,
        kind: Kind,
        call: Option<&str>,
    ) -> Result<u64, StreamError> {
        let mut id = optional_id(outer, "item_id")?;
        let snapshot = item.get("type").is_some_and(|kind| {
            kind == "function_call" || kind == "message" || kind == "reasoning"
        });
        if snapshot {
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
        let slot = match position {
            Some(slot) => slot,
            None if id.is_none() && !snapshot && kind != Kind::Function => return Ok(0),
            None if id.is_none() && !snapshot => 0,
            None => self
                .output
                .last_key_value()
                .map_or(0, |(i, _)| i.saturating_add(1)),
        };
        if self.output.len() >= MAX_ITEMS && !self.output.contains_key(&slot) {
            return Err(StreamError::OversizedEvent);
        }
        let binding = self.output.entry(slot).or_insert(Output {
            kind,
            id: None,
            encrypted: None,
        });
        if binding.kind != kind {
            return Err(BAD);
        }
        if let Some(id) = id {
            bind(&mut binding.id, Some(id.clone()))?;
            self.items.insert(id, slot);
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
        let mut call_id = optional_id(item, "call_id")?;
        bind(&mut call_id, optional_id(outer, "call_id")?)?;
        let slot = self.position(outer, item, index, Kind::Function, call_id.as_deref())?;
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
        let prior = pending.bytes;
        pending.update(kind, item)?;
        charge(&mut self.retained, pending.bytes - prior, MAX_OUTPUT)
    }

    fn piece(
        &mut self,
        key: (Part, u64, u64),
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
        charge(&mut self.retained, new.len(), MAX_OUTPUT)?;
        piece.text.push_str(new);
        if key.0 == Part::Summary {
            emit(ChatEvent {
                metadata: Value::Null,
                delta: Some(Delta {
                    reasoning_details: json!([{"type":"reasoning.summary","summary":new}]),
                    ..Delta::default()
                }),
            });
        } else {
            text(&json!(new), key.0 == Part::Reasoning, emit)?;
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
        let class = if summary {
            Kind::Reasoning
        } else {
            Kind::Message
        };
        let slot = self.position(outer, item, index, class, None)?;
        if summary && kind != "response.output_item.added" {
            self.reasoning(slot, item)?;
        }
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
                    (
                        if summary { Part::Summary } else { Part::Answer },
                        slot,
                        idx as u64,
                    ),
                    &part["text"],
                    false,
                    None,
                    emit,
                )?;
            }
        }
        Ok(())
    }

    fn reasoning(&mut self, slot: u64, item: &Value) -> Result<(), StreamError> {
        let binding = self.output.get_mut(&slot).ok_or(BAD)?;
        if item
            .get("status")
            .is_some_and(|s| !s.is_null() && s != "completed")
        {
            return Err(BAD);
        }
        if item["encrypted_content"].is_null() {
            return Ok(());
        }
        let encrypted = item["encrypted_content"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or(BAD)?;
        if let Some(prior) = &binding.encrypted {
            return if prior == encrypted { Ok(()) } else { Err(BAD) };
        }
        charge(&mut self.retained, encrypted.len(), MAX_OUTPUT)?;
        binding.encrypted = Some(encrypted.to_owned());
        Ok(())
    }

    fn commit(&mut self, tools: &mut ToolCalls) -> Result<(), StreamError> {
        let mut outputs = std::mem::take(&mut self.output).into_iter().peekable();
        for (index, slot) in std::mem::take(&mut self.pending) {
            let mut items = Vec::new();
            while let Some((_, item)) = outputs.next_if(|(position, _)| *position < index) {
                if tools.capture_replay {
                    if let Some(row) = item.replay() {
                        items.push(row);
                    }
                }
            }
            tools.start(index, slot.complete(items)?, 0)?;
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
        charge(&mut self.received, bytes, MAX_OUTPUT * 4)?;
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
            | "response.reasoning.delta"
            | "response.reasoning_text.delta"
            | "response.reasoning_text.done"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_summary_text.done"
            | "response.reasoning_summary_part.added"
            | "response.reasoning_summary_part.done" => {
                let (part, class) = if kind.contains("summary") {
                    (Part::Summary, Kind::Reasoning)
                } else if kind.starts_with("response.reasoning") {
                    (Part::Reasoning, Kind::Reasoning)
                } else {
                    (Part::Answer, Kind::Message)
                };
                if class == Kind::Reasoning
                    && (frame["redacted"] == true
                        || frame["private"] == true
                        || frame["encrypted"] == true
                        || (kind == "response.reasoning_text.done" && !frame["text"].is_string()))
                {
                    return Ok(());
                }
                let slot = self.position(&frame, &frame, None, class, None)?;
                let idx = frame[if part == Part::Summary {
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
                    (part, slot, idx),
                    raw,
                    delta,
                    frame["sequence_number"].as_u64(),
                    emit,
                )
            }
            "response.output_item.added" | "response.output_item.done" => {
                if frame["item"]["type"] == "function_call" {
                    tools.reserve(0, 1)?;
                }
                self.item(kind, &frame, &frame["item"], None, emit)
            }
            "response.function_call_arguments.delta" | "response.function_call_arguments.done" => {
                tools.reserve(0, 1)?;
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
                    for (&index, output) in &self.output {
                        let slot = usize::try_from(index).map_err(|_| BAD)?;
                        if output.kind == Kind::Function || output.encrypted.is_some() {
                            let row = rows.get(slot).ok_or(BAD)?;
                            if output.encrypted.is_some()
                                && row["encrypted_content"].is_null()
                                && (output.id.is_none()
                                    || output.id.as_deref() != row["id"].as_str())
                            {
                                return Err(BAD);
                            }
                        }
                    }
                    if rows.iter().any(|row| row["type"] == "function_call") {
                        tools.reserve(0, 1)?;
                    }
                    for (index, item) in rows.iter().enumerate() {
                        self.item(kind, &frame, item, Some(index as u64), emit)?;
                    }
                }
                self.commit(tools)?;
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
            | "response.output_text.annotation.added"
            | "response.refusal.delta"
            | "response.refusal.done" => Ok(()),
            _ => Err(StreamError::MalformedEvent),
        }
    }
}

#[cfg(test)]
mod replay_tests {
    use super::*;

    fn done(index: usize, item: &Value) -> Value {
        json!({"type":"response.output_item.done","output_index":index,"item":item})
    }

    fn complete(rows: &[Value]) -> Value {
        json!({"type":"response.completed","response":{"output":rows}})
    }

    fn tool() -> Value {
        json!({"type":"function_call","id":"fc","call_id":"call","name":"ipython","arguments":"{\"code\":\"ok\"}"})
    }

    fn opaque() -> Value {
        json!({"type":"reasoning","id":"rs","encrypted_content":"opaque"})
    }

    fn collect(frames: Vec<Value>, budget: usize) -> Result<Vec<ToolCall>, StreamError> {
        let mut stream = Responses {
            retained: MAX_OUTPUT - budget,
            ..Default::default()
        };
        let mut tools = ToolCalls::default();
        tools.capture_replay = true;
        for frame in frames {
            let bytes = frame.to_string().len();
            stream.receive(frame, bytes, &mut tools, &mut |_| {})?;
        }
        tools.complete()
    }

    #[test]
    fn inconsistent_replay_or_slot_cannot_finalize_a_tool() {
        let one = opaque();
        let mut conflict = one.clone();
        conflict["encrypted_content"] = json!("different");
        let mut wrong_id = one.clone();
        wrong_id["id"] = json!("other");
        let mut wrong_status = one.clone();
        wrong_status["status"] = json!("in_progress");
        for events in [
            vec![done(0, &one), complete(&[conflict.clone(), tool()])],
            vec![
                done(0, &one),
                done(0, &conflict),
                complete(&[one.clone(), tool()]),
            ],
            vec![done(0, &one), complete(&[wrong_id, tool()])],
            vec![done(0, &one), complete(&[tool()])],
            vec![done(1, &one), complete(&[tool()])],
            vec![done(1, &one), complete(&[one.clone(), tool()])],
            vec![complete(&[wrong_status, tool()])],
            vec![complete(&[
                json!({"type":"reasoning","encrypted_content":[]}),
                tool(),
            ])],
            vec![complete(&[
                json!({"type":"reasoning","encrypted_content":" "}),
                tool(),
            ])],
            vec![complete(&[one.clone(), one, tool()])],
        ] {
            assert_eq!(collect(events, MAX_OUTPUT).unwrap_err(), BAD);
        }
    }

    #[test]
    fn matching_aliases_and_repeated_snapshots_are_charged_and_committed_once() {
        let tool = tool();
        let args = &tool["arguments"];
        let arg_bytes = args.as_str().unwrap().len();
        let delta = json!({"type":"response.function_call_arguments.delta","item_id":"fc","sequence_number":12,"delta":args});
        let events = vec![
            done(0, &opaque()),
            json!({"type":"response.output_item.added","output_index":1,
                "item":{"id":"fc","type":"function_call","arguments":"","call_id":"call"}}),
            delta.clone(),
            delta,
            json!({"type":"response.function_call_arguments.done","item_id":"fc","arguments":args}),
            json!({"type":"response.output_item.done","item":tool}),
            complete(&[opaque(), tool]),
        ];
        let budget = arg_bytes + "opaque".len();
        let calls = collect(events.clone(), budget).unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].args["code"], "ok");
        assert_eq!(
            calls[0].provider_replay["responses"]["reasoning_items"],
            json!([opaque()])
        );
        assert_eq!(
            collect(events.clone(), budget - 1).unwrap_err(),
            StreamError::OversizedEvent
        );
        let mut tamper = events;
        tamper[3]["delta"] = json!("changed");
        assert_eq!(collect(tamper, budget).unwrap_err(), BAD);
    }

    #[test]
    fn unfinished_tool_outputs_never_release_replay_and_all_text_is_bounded() {
        for terminal in ["response.cancelled", "response.incomplete"] {
            let events = vec![
                done(0, &opaque()),
                done(1, &tool()),
                json!({"type":terminal,"response":{}}),
            ];
            assert!(collect(events, MAX_OUTPUT).unwrap().is_empty());
        }
        for kind in [
            "response.output_text.delta",
            "response.reasoning_text.delta",
            "response.reasoning_summary_text.delta",
        ] {
            let events = vec![json!({"type":kind,"delta":"🙂"}), done(0, &opaque())];
            assert_eq!(collect(events, 9).unwrap_err(), StreamError::OversizedEvent);
        }
    }
}

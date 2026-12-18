use super::{
    activity, text, tool_call, usage, ChatEvent, Disposition, StreamError, ToolCalls, Value,
};
use std::collections::HashMap;

#[derive(Clone, Copy, Eq, PartialEq)]
enum Block {
    Text,
    Thinking,
    Tool,
    Redacted,
}

#[derive(Default)]
pub(super) struct Messages {
    pub(super) finish: Option<Disposition>,
    pub(super) done: bool,
    started: bool,
    unframed_text: bool,
    expects_tools: bool,
    pending: HashMap<u64, Block>,
    last_index: Option<u64>,
}

impl Messages {
    fn index(&self, frame: &Value, start: bool) -> Result<u64, StreamError> {
        if let Some(index) = frame.get("index") {
            return index.as_u64().ok_or(StreamError::MalformedEvent);
        }
        if start {
            match self.last_index {
                Some(index) => index.checked_add(1).ok_or(StreamError::MalformedEvent),
                None => Ok(0),
            }
        } else {
            self.last_index.ok_or(StreamError::MalformedEvent)
        }
    }

    fn open(
        &mut self,
        frame: &Value,
        bytes: usize,
        tools: &mut ToolCalls,
        emit: &mut impl FnMut(ChatEvent),
    ) -> Result<(), StreamError> {
        let index = self.index(frame, true)?;
        if self.unframed_text || self.last_index.is_some_and(|last| index <= last) {
            return Err(StreamError::MalformedToolStream);
        }
        if self.pending.len() >= 1024 {
            return Err(StreamError::OversizedEvent);
        }
        let block = &frame["content_block"];
        let kind = match block["type"].as_str() {
            Some("tool_use") => {
                let call = tool_call(block, "input", format!("toolu_{index}"))?;
                tools.start(index, call, bytes)?;
                activity(emit);
                Block::Tool
            }
            Some("text") => {
                if let Some(initial) = block.get("text") {
                    text(initial, false, emit)?;
                }
                Block::Text
            }
            Some("thinking") => {
                if let Some(initial) = block.get("thinking") {
                    text(initial, true, emit)?;
                }
                Block::Thinking
            }
            Some("redacted_thinking") => Block::Redacted,
            _ => return Err(StreamError::MalformedEvent),
        };
        self.last_index = Some(index);
        self.pending.insert(index, kind);
        Ok(())
    }

    fn delta(
        &mut self,
        frame: &Value,
        bytes: usize,
        tools: &mut ToolCalls,
        emit: &mut impl FnMut(ChatEvent),
    ) -> Result<(), StreamError> {
        let delta = &frame["delta"];
        if self.last_index.is_none() {
            if frame.get("index").is_some_and(|index| !index.is_u64()) {
                return Err(StreamError::MalformedEvent);
            }
            self.unframed_text = true;
            return match delta["type"].as_str() {
                Some("text_delta") => text(&delta["text"], false, emit),
                Some("thinking_delta") => text(&delta["thinking"], true, emit),
                _ => Err(StreamError::MalformedEvent),
            };
        }
        let index = self.index(frame, false)?;
        let block = self.pending.get(&index).copied();
        match delta["type"].as_str() {
            Some("input_json_delta") if block == Some(Block::Tool) => {
                let fragment = delta["partial_json"]
                    .as_str()
                    .ok_or(StreamError::MalformedToolStream)?;
                tools.append(index, fragment, bytes)
            }
            Some("text_delta") if block == Some(Block::Text) => text(&delta["text"], false, emit),
            Some("thinking_delta") if block == Some(Block::Thinking) => {
                text(&delta["thinking"], true, emit)
            }
            Some("signature_delta")
                if block == Some(Block::Thinking) && delta["signature"].is_string() =>
            {
                Ok(())
            }
            Some("citations_delta") if block == Some(Block::Text) => Ok(()),
            _ => Err(StreamError::MalformedEvent),
        }
    }

    pub(super) fn receive(
        &mut self,
        frame: Value,
        bytes: usize,
        tools: &mut ToolCalls,
        emit: &mut impl FnMut(ChatEvent),
    ) -> Result<(), StreamError> {
        let kind = frame["type"].as_str().ok_or(StreamError::MalformedEvent)?;
        if self.finish.is_some() && !matches!(kind, "message_stop" | "ping" | "error") {
            return Err(StreamError::MalformedEvent);
        }
        match kind {
            "message_start"
                if !self.started
                    && !self.unframed_text
                    && self.last_index.is_none()
                    && frame["message"].is_object() =>
            {
                self.started = true;
                usage(&frame["message"]["usage"], emit)
            }
            "content_block_start" => self.open(&frame, bytes, tools, emit),
            "content_block_delta" => self.delta(&frame, bytes, tools, emit),
            "content_block_stop" => {
                let index = self.index(&frame, false)?;
                self.pending
                    .remove(&index)
                    .ok_or(StreamError::MalformedEvent)?;
                Ok(())
            }
            "message_delta" => {
                usage(&frame["usage"], emit)?;
                if !frame["delta"].is_object() {
                    return Err(StreamError::MalformedEvent);
                }
                let reason = &frame["delta"]["stop_reason"];
                if reason.is_null() {
                    return Ok(());
                }
                self.finish = Some(match reason.as_str().ok_or(StreamError::MalformedEvent)? {
                    "tool_use" => {
                        self.expects_tools = true;
                        Disposition::Stop
                    }
                    "end_turn" | "stop_sequence" => Disposition::Stop,
                    "max_tokens" | "model_context_window_exceeded" => Disposition::Truncated,
                    "cancelled" | "canceled" | "aborted" => Disposition::Aborted,
                    _ => Disposition::Error,
                });
                Ok(())
            }
            "message_stop" => {
                self.done = true;
                self.finish.get_or_insert(Disposition::Stop);
                Ok(())
            }
            "ping" => Ok(()),
            "error" => Err(StreamError::ProviderError),
            _ => Err(StreamError::MalformedEvent),
        }
    }

    pub(super) fn validate(&self, has_tools: bool) -> Result<(), StreamError> {
        if self.finish == Some(Disposition::Stop) {
            if !self.pending.is_empty() {
                return Err(StreamError::IncompleteEof);
            }
            if has_tools != self.expects_tools {
                return Err(StreamError::MalformedToolStream);
            }
        }
        Ok(())
    }
}

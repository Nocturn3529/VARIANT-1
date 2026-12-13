mod anthropic;
mod gemini;
mod responses;

use super::{
    response::receipt, ChatEvent, Delta, Disposition, Endpoint, StreamError, ToolCall, ToolCalls,
};
use serde_json::{json, Map, Value};

enum State {
    Anthropic(anthropic::Messages),
    Gemini(gemini::GenerateContent),
    Responses(responses::Responses),
}

pub(super) struct Provider(State, Option<receipt::Receipt>);

impl Provider {
    pub(super) fn new(endpoint: Endpoint) -> Option<Self> {
        let state = match endpoint {
            Endpoint::Anthropic => State::Anthropic(Default::default()),
            Endpoint::Gemini => State::Gemini(Default::default()),
            Endpoint::Responses => State::Responses(Default::default()),
            _ => return None,
        };
        Some(Self(state, None))
    }

    pub(super) fn observe(&mut self, receipt: &receipt::Receipt) {
        if receipt.receiver_count() > 0 {
            self.1 = Some(receipt.clone());
        }
    }

    pub(super) fn receive(
        &mut self,
        payload: Value,
        wire_bytes: usize,
        tools: &mut ToolCalls,
        emit: &mut impl FnMut(ChatEvent),
    ) -> Result<(), StreamError> {
        if let Some(observed) = &self.1 {
            let source = match &self.0 {
                State::Anthropic(_) => &payload["message"],
                State::Responses(_) => &payload["response"],
                State::Gemini(_) => &payload,
            };
            receipt::observe(observed, source);
        }
        match &mut self.0 {
            State::Anthropic(state) => state.receive(payload, wire_bytes, tools, emit),
            State::Responses(state) => state.receive(payload, wire_bytes, tools, emit),
            State::Gemini(state) => state.receive(payload, wire_bytes, tools, emit),
        }
    }

    pub(super) fn finish(&self) -> Option<Disposition> {
        match &self.0 {
            State::Anthropic(state) => state.finish,
            State::Gemini(state) => state.finish,
            State::Responses(state) => state.finish,
        }
    }

    pub(super) fn done(&self) -> bool {
        matches!(&self.0,State::Anthropic(state) if state.done)
            || matches!(&self.0,State::Responses(state) if state.finish.is_some())
    }

    pub(super) fn validate(&self, has_tools: bool) -> Result<(), StreamError> {
        if self.finish().is_none() {
            return Err(StreamError::IncompleteEof);
        }
        if let State::Anthropic(state) = &self.0 {
            state.validate(has_tools)?;
        }
        Ok(())
    }
}

fn usage(raw: &Value, emit: &mut impl FnMut(ChatEvent)) -> Result<(), StreamError> {
    match raw {
        Value::Object(_) => emit(ChatEvent {
            metadata: json!({"usage":raw}),
            delta: None,
        }),
        Value::Null => (),
        _ => return Err(StreamError::MalformedEvent),
    }
    Ok(())
}

fn text(raw: &Value, thinking: bool, emit: &mut impl FnMut(ChatEvent)) -> Result<(), StreamError> {
    let content = raw.as_str().ok_or(StreamError::MalformedEvent)?;
    if !content.is_empty() {
        let mut delta = Delta::default();
        if thinking {
            delta.reasoning = content.to_owned();
        } else {
            delta.content = content.to_owned();
        }
        emit(ChatEvent {
            metadata: Value::Null,
            delta: Some(delta),
        });
    }
    Ok(())
}

fn activity(emit: &mut impl FnMut(ChatEvent)) {
    emit(ChatEvent {
        metadata: Value::Null,
        delta: Some(Delta {
            activity: 1,
            ..Delta::default()
        }),
    });
}

fn tool_call(raw: &Value, args_key: &str, default_id: String) -> Result<ToolCall, StreamError> {
    let id = match raw.get("id") {
        None | Some(Value::Null) => default_id,
        Some(Value::String(id)) if id.is_empty() => default_id,
        Some(Value::String(id)) if !id.trim().is_empty() => id.clone(),
        _ => return Err(StreamError::MalformedToolStream),
    };
    let tool = raw["name"]
        .as_str()
        .filter(|name| !name.trim().is_empty())
        .ok_or(StreamError::MalformedToolStream)?
        .to_owned();
    let args = match raw.get(args_key) {
        None => Map::new(),
        Some(Value::Object(value)) => value.clone(),
        _ => return Err(StreamError::MalformedToolStream),
    };
    Ok(ToolCall {
        id,
        tool,
        args,
        provider_replay: Map::new(),
        argument_error: None,
    })
}

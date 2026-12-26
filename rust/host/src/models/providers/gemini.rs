use super::{
    activity, json, text, tool_call, usage, ChatEvent, Disposition, StreamError, ToolCalls, Value,
};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct GenerateContent {
    pub(super) finish: Option<Disposition>,
    identified: HashMap<String, Value>,
    anonymous: HashMap<(usize, String), Value>,
}

impl GenerateContent {
    fn call(
        &mut self,
        part: &Value,
        index: usize,
        bytes: usize,
        tools: &mut ToolCalls,
        emit: &mut impl FnMut(ChatEvent),
    ) -> Result<(), StreamError> {
        let raw = &part["functionCall"];
        if raw.get("partialArgs").is_some() || raw.get("willContinue").is_some_and(|v| v != false) {
            return Err(StreamError::MalformedToolStream);
        }
        tools.reserve(bytes, 0)?;
        let ordinal = self.identified.len() + self.anonymous.len();
        let mut call = tool_call(raw, "args", format!("gemini_{ordinal}"))?;
        let mut replay = json!({"candidate_index":0,"part_index":index});
        if let (Some(a), Some(b)) = (part.get("thoughtSignature"), part.get("thought_signature")) {
            if a != b {
                return Err(StreamError::MalformedToolStream);
            }
        }
        if let Some(value) = part
            .get("thoughtSignature")
            .or_else(|| part.get("thought_signature"))
        {
            let signature = value.as_str().ok_or(StreamError::MalformedToolStream)?;
            if !signature.is_empty() {
                replay["thought_signature"] = json!(signature);
            }
        }
        if raw["id"].as_str().is_some_and(|id| !id.is_empty()) {
            replay["id"] = json!(call.id);
            let fingerprint = json!([call.tool, call.args, replay["thought_signature"]]);
            if let Some(previous) = self.identified.get(&call.id) {
                if *previous != fingerprint {
                    return Err(StreamError::MalformedToolStream);
                }
                return Ok(());
            }
            self.identified.insert(call.id.clone(), fingerprint);
        } else {
            let fingerprint = (index, json!([call.tool, call.args]).to_string());
            if let Some(previous) = self.anonymous.get(&fingerprint) {
                if *previous != replay["thought_signature"] {
                    return Err(StreamError::MalformedToolStream);
                }
                return Ok(());
            }
            self.anonymous
                .insert(fingerprint, replay["thought_signature"].clone());
        }
        call.provider_replay.insert("gemini".into(), replay);
        tools.start(ordinal as u64, call, 0)?;
        activity(emit);
        Ok(())
    }

    pub(super) fn receive(
        &mut self,
        frame: Value,
        mut bytes: usize,
        tools: &mut ToolCalls,
        emit: &mut impl FnMut(ChatEvent),
    ) -> Result<(), StreamError> {
        if !frame["promptFeedback"]["blockReason"].is_null() {
            return Err(StreamError::ProviderError);
        }
        usage(&frame["usageMetadata"], emit)?;
        let candidates = match frame.get("candidates") {
            Some(Value::Array(candidates)) => candidates,
            None if frame["usageMetadata"].is_object() => return Ok(()),
            _ => return Err(StreamError::MalformedEvent),
        };
        if candidates.is_empty() {
            return Ok(());
        }
        let [candidate] = candidates.as_slice() else {
            return Err(StreamError::MalformedEvent);
        };
        if !candidate.is_object()
            || candidate
                .get("index")
                .is_some_and(|v| v.as_u64() != Some(0))
            || self.finish.is_some()
        {
            return Err(StreamError::MalformedEvent);
        }
        if let Some(content) = candidate.get("content") {
            if !content.is_object() || content.get("role").is_some_and(|role| role != "model") {
                return Err(StreamError::MalformedEvent);
            }
            if let Some(parts) = content.get("parts") {
                let rows = parts.as_array().ok_or(StreamError::MalformedEvent)?;
                for (index, part) in rows.iter().enumerate() {
                    if part.as_object().is_some_and(|fields| fields.is_empty()) {
                        continue;
                    }
                    if part.get("thought").is_some_and(|v| !v.is_boolean()) {
                        return Err(StreamError::MalformedEvent);
                    }
                    match (part.get("text"), part.get("functionCall")) {
                        (Some(token), None) => text(token, part["thought"] == true, emit)?,
                        (None, Some(_)) if part["thought"] != true => {
                            self.call(part, index, bytes, tools, emit)?;
                            bytes = 0;
                        }
                        _ => return Err(StreamError::MalformedEvent),
                    }
                }
            }
        }
        if let Some(reason) = candidate.get("finishReason").filter(|v| !v.is_null()) {
            self.finish = Some(match reason.as_str().ok_or(StreamError::MalformedEvent)? {
                "FINISH_REASON_UNSPECIFIED" => return Ok(()),
                "STOP" => Disposition::Stop,
                "MAX_TOKENS" => Disposition::Truncated,
                "CANCELLED" | "CANCELED" | "ABORTED" => Disposition::Aborted,
                _ => Disposition::Error,
            });
        }
        Ok(())
    }
}

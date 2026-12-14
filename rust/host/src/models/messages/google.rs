use super::{AssistantTurn, Fingerprint, PendingReplay, ResponseError, ResponsesReplay};
use crate::models::{StreamError, MAX_FRAME_CHARS};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use zeroize::Zeroizing;

const INVALID: ResponseError = ResponseError::InvalidMessages;
const MALFORMED: ResponseError = ResponseError::Stream(StreamError::MalformedToolStream);

struct Call {
    id: Option<Zeroizing<String>>,
    signature: Option<Zeroizing<String>>,
    name: String,
    args: Fingerprint,
}

#[derive(Default)]
pub(super) struct Ledger {
    calls: HashMap<String, Call>,
    providers: HashSet<Fingerprint>,
    bytes: usize,
}

fn hash(value: &impl serde::Serialize) -> Result<Fingerprint, ResponseError> {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, value).map_err(|_| INVALID)?;
    Ok(hash.finalize().into())
}

pub(in crate::models) fn private_calls(turn: &mut AssistantTurn) -> Result<(), ResponseError> {
    for call in &mut turn.tool_calls {
        let mut replay = call.provider_replay.remove("gemini").ok_or(MALFORMED)?;
        let row = replay.as_object_mut().ok_or(MALFORMED)?;
        row.retain(|key, _| matches!(key.as_str(), "id" | "thought_signature"));
        if row.iter().any(|(key, value)| {
            value.as_str().is_none_or(|s| {
                s.is_empty()
                    || s.len() > if key == "id" { 4096 } else { MAX_FRAME_CHARS }
                    || s.chars().any(char::is_control)
            })
        }) {
            return Err(MALFORMED);
        }
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|_| ResponseError::Configuration)?;
        call.id = format!("gcall_{:032x}", u128::from_be_bytes(bytes));
        call.provider_replay.insert("google".into(), replay);
    }
    Ok(())
}

impl ResponsesReplay {
    pub(super) fn bind_google(
        &self,
        scope: Value,
        history: &[Value],
        payload: &Value,
    ) -> Result<PendingReplay, ResponseError> {
        if scope.is_null() || !payload["contents"].is_array() {
            return Err(ResponseError::Configuration);
        }
        let mut pending = self.stage(json!(["google", scope]), history)?;
        pending.state.google.get_or_insert_with(Ledger::default);
        Ok(pending)
    }
}

impl Ledger {
    pub(super) fn record(&mut self, turn: &mut AssistantTurn) -> Result<(), ResponseError> {
        for call in &mut turn.tool_calls {
            let mut replay = call.provider_replay.remove("google").ok_or(MALFORMED)?;
            let mut take = |key| match replay.as_object_mut().ok_or(MALFORMED)?.remove(key) {
                Some(Value::String(s)) => Ok(Some(Zeroizing::new(s))),
                None => Ok(None),
                _ => Err(MALFORMED),
            };
            let id = take("id")?;
            let signature = take("thought_signature")?;
            if let Some(id) = &id {
                if !self.providers.insert(Sha256::digest(id.as_bytes()).into()) {
                    return Err(MALFORMED);
                }
            }
            self.bytes = self.bytes.saturating_add(
                id.as_ref().map_or(0, |s| s.len()) + signature.as_ref().map_or(0, |s| s.len()),
            );
            if self.bytes > MAX_FRAME_CHARS * 4 || self.calls.len() >= 4096 {
                return Err(ResponseError::Stream(StreamError::OversizedEvent));
            }
            let data = Call {
                id,
                signature,
                name: call.tool.clone(),
                args: hash(&call.args)?,
            };
            if self.calls.insert(call.id.clone(), data).is_some() {
                return Err(MALFORMED);
            }
        }
        Ok(())
    }

    pub(super) fn apply(&self, payload: &mut Value) -> Result<(), ResponseError> {
        let contents = payload["contents"].as_array_mut().ok_or(INVALID)?;
        let mut calls = HashSet::new();
        let mut results = HashSet::new();
        let mut changes = Vec::new();
        for (row, content) in contents.iter().enumerate() {
            for (index, part) in content["parts"]
                .as_array()
                .ok_or(INVALID)?
                .iter()
                .enumerate()
            {
                if part.get("thoughtSignature").is_some() || part.get("thought_signature").is_some()
                {
                    return Err(INVALID);
                }
                let (key, response) = match (part.get("functionCall"), part.get("functionResponse"))
                {
                    (None, None) => continue,
                    (Some(_), None) if content["role"] == "model" => ("functionCall", false),
                    (None, Some(_)) if content["role"] == "user" => ("functionResponse", true),
                    _ => return Err(INVALID),
                };
                let item = &part[key];
                let id = item["id"].as_str().ok_or(INVALID)?;
                let Some(call) = self.calls.get(id) else {
                    if self
                        .providers
                        .contains(&Fingerprint::from(Sha256::digest(id)))
                    {
                        return Err(INVALID);
                    }
                    continue;
                };
                if item["name"] != call.name
                    || if response {
                        !calls.contains(id) || !results.insert(id)
                    } else {
                        !calls.insert(id) || hash(&item["args"])? != call.args
                    }
                {
                    return Err(INVALID);
                }
                changes.push((row, index, key, call));
            }
        }
        if results.len() != self.calls.len() {
            return Err(INVALID);
        }
        for (row, index, key, call) in changes {
            let part = &mut contents[row]["parts"][index];
            if let Some(provider) = &call.id {
                part[key]["id"] = provider.as_str().into();
            } else {
                part[key].as_object_mut().ok_or(INVALID)?.remove("id");
            }
            if key == "functionCall" {
                if let Some(signature) = &call.signature {
                    part["thoughtSignature"] = signature.as_str().into();
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

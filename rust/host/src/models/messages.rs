use super::{parse_json, AssistantTurn, Endpoint, ResponseError, ToolCall};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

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

fn image_url(block: &Value) -> Result<String, ResponseError> {
    let raw = if block["type"] == "image" {
        block["source"]["data"]
            .as_str()
            .or_else(|| block["source"]["url"].as_str())
    } else {
        block["image_url"]["url"]
            .as_str()
            .or_else(|| block["image_url"].as_str())
            .or_else(|| block["url"].as_str())
    }
    .map(str::trim)
    .filter(|s| !s.is_empty())
    .ok_or(ResponseError::InvalidMessages)?;
    if raw.starts_with("https://") || raw.starts_with("http://") {
        return Ok(raw.to_owned());
    }
    let mut declared = block["media_type"]
        .as_str()
        .or_else(|| block["source"]["media_type"].as_str())
        .unwrap_or("image/png");
    let data = if let Some(url) = raw.strip_prefix("data:") {
        let (mime, data) = url
            .split_once(";base64,")
            .ok_or(ResponseError::InvalidMessages)?;
        declared = mime;
        data
    } else {
        raw
    };
    let prefix = STANDARD
        .decode(&data.as_bytes()[..data.len().min(128)])
        .unwrap_or_default();
    let mime = if prefix.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if prefix.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if prefix.starts_with(b"GIF87a") || prefix.starts_with(b"GIF89a") {
        "image/gif"
    } else if prefix.starts_with(b"RIFF") && prefix.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else {
        declared
    };
    if !mime.starts_with("image/") || data.is_empty() {
        return Err(ResponseError::InvalidMessages);
    }
    Ok(format!("data:{mime};base64,{data}"))
}

fn image(part: &Value, endpoint: Endpoint) -> Result<Value, ResponseError> {
    let url = image_url(part)?;
    Ok(match endpoint {
        Endpoint::Cloud | Endpoint::Local => {
            json!({"type":"image_url","image_url":{"url":url,"detail":"high"}})
        }
        Endpoint::Responses => json!({"type":"input_image","image_url":url,"detail":"high"}),
        Endpoint::Anthropic | Endpoint::Gemini => {
            if let Some((mime, data)) = url
                .strip_prefix("data:")
                .and_then(|s| s.split_once(";base64,"))
            {
                if endpoint == Endpoint::Gemini {
                    json!({"inline_data":{"mime_type":mime,"data":data}})
                } else {
                    json!({"type":"image","source":{"type":"base64","media_type":mime,"data":data}})
                }
            } else if endpoint == Endpoint::Anthropic {
                json!({"type":"image","source":{"type":"url","url":url}})
            } else {
                return Err(ResponseError::InvalidMessages);
            }
        }
    })
}

fn content(raw: &Value, role: &str, endpoint: Endpoint) -> Result<Vec<Value>, ResponseError> {
    let parts = match raw {
        Value::Null => return Ok(Vec::new()),
        Value::String(_) => std::slice::from_ref(raw),
        Value::Array(items) => items.as_slice(),
        _ => return Err(ResponseError::InvalidMessages),
    };
    let mut blocks = Vec::with_capacity(parts.len());
    for part in parts {
        let text = if let Some(text) = part.as_str() {
            text
        } else {
            match part["type"].as_str() {
                Some("text" | "input_text" | "output_text") => part["text"]
                    .as_str()
                    .ok_or(ResponseError::InvalidMessages)?,
                Some("image" | "image_url" | "input_image") if role == "user" => {
                    blocks.push(image(part, endpoint)?);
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

fn tool_result(raw: &Value, link: Link, endpoint: Endpoint) -> Value {
    let output = match &raw["content"] {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    match endpoint {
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
    }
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
                let mut row = json!({"type":"message","role":role,"content":[block]});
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
    rendered.push(json!({"role":role,(key):blocks}));
}

fn append_replay(call: &Value, rows: &mut Vec<Value>, seen: &mut HashSet<String>) {
    let Some(parts) = call
        .pointer("/provider_replay/responses/reasoning_items")
        .and_then(Value::as_array)
    else {
        return;
    };
    for part in parts {
        if part["type"] != "reasoning" {
            continue;
        }
        let Some(encrypted) = part["encrypted_content"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let id = part["id"].as_str().filter(|s| !s.is_empty());
        if !seen.insert(id.unwrap_or(encrypted).to_owned()) {
            continue;
        }
        let mut entry = json!({"type":"reasoning","encrypted_content":encrypted});
        if let Some(id) = id {
            entry["id"] = json!(id);
        }
        for key in ["summary", "content"] {
            if part[key].is_array() {
                entry[key] = part[key].clone();
            }
        }
        rows.push(entry);
    }
}

pub(super) fn render(
    messages: &[Value],
    endpoint: Endpoint,
) -> Result<(String, Vec<Value>), ResponseError> {
    let mut used = HashSet::new();
    let mut pending = HashMap::new();
    let mut replayed = HashSet::new();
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
            let mut id = source_id(&raw["tool_call_id"]);
            if id.is_empty() {
                id = source_id(&raw["id"]);
            }
            let link = if id.is_empty() && pending.len() == 1 {
                pending.drain().next().unwrap().1
            } else {
                pending.remove(id).ok_or(ResponseError::InvalidMessages)?
            };
            let result = tool_result(raw, link, endpoint);
            if endpoint.chat_completions() {
                rendered.push(result);
            } else {
                append(&mut rendered, role, vec![result], endpoint);
            }
            continue;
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
                if endpoint == Endpoint::Responses {
                    append_replay(call, &mut rows, &mut replayed);
                }
                let (link, row) = tool_call(call, &id, &mut used, endpoint, (number, index))?;
                if pending.insert(id, link).is_some() {
                    return Err(ResponseError::InvalidMessages);
                }
                rows.push(row);
            }
        }
        if endpoint.chat_completions() {
            let mut message = json!({"role":role,"content":chat_content(blocks)});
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
    pub fn assistant_message(&self) -> Value {
        let mut message = json!({"role":"assistant","content":self.text.trim()});
        if !self.tool_calls.is_empty() {
            let rows = self.tool_calls.iter().map(|call| {
                let mut row = json!({
                    "id":call.id,"type":"function",
                    "function":{"name":call.tool,"arguments":Value::Object(call.args.clone()).to_string()}
                });
                if !call.provider_replay.is_empty() {
                    row["provider_replay"] = json!(call.provider_replay);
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

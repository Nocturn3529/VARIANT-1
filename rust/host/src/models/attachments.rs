use super::{Endpoint, ResponseError, ToolCall};
use base64::{
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
    Engine,
};
use serde_json::{json, Value};

const BAD: ResponseError = ResponseError::InvalidMessages;
const MAX_IMAGE: usize = 8_000_000;
const MAX_TOTAL: usize = 18_000_000;
const MAX_PARTS: usize = 8;
const MAX_DOCUMENT_CHARS: usize = 100_000;

enum Media<'a> {
    Inline { mime: &'static str, data: &'a str },
    Remote(&'a str),
}

fn sniff(bytes: &[u8]) -> Result<&'static str, ResponseError> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Ok("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Ok("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Ok("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Ok("image/webp")
    } else {
        Err(BAD)
    }
}

fn inspect(data: &str) -> Result<&'static str, ResponseError> {
    if data.is_empty() || data.len() > MAX_IMAGE || data.trim_end_matches('=').contains('=') {
        return Err(BAD);
    }
    let mut buf = [0; 3072];
    let mut mime = None;
    for chunk in data.as_bytes().chunks(4096) {
        let decoder = if chunk.len() % 4 == 0 {
            &STANDARD
        } else {
            &STANDARD_NO_PAD
        };
        let n = decoder.decode_slice(chunk, &mut buf).map_err(|_| BAD)?;
        if mime.is_none() {
            mime = Some(sniff(&buf[..n])?);
        }
    }
    mime.ok_or(BAD)
}

impl<'a> Media<'a> {
    fn parse(block: &'a Value, tool: bool) -> Result<Self, ResponseError> {
        let kind = block
            .get("type")
            .map(|v| v.as_str().ok_or(BAD))
            .transpose()?;
        let raw = match kind {
            Some("image_url" | "input_image") => match (block.get("image_url"), block.get("url")) {
                (Some(image), None) => image["url"].as_str().or_else(|| image.as_str()),
                (None, Some(url)) => url.as_str(),
                _ => None,
            },
            Some("image") if block.get("source").is_some() => {
                let source = &block["source"];
                match (source.get("type"), source.get("data"), source.get("url")) {
                    (kind, Some(data), None) if kind.is_none_or(|k| k == "base64") => data.as_str(),
                    (kind, None, Some(url)) if kind.is_none_or(|k| k == "url") => url.as_str(),
                    _ => None,
                }
            }
            Some("image") | None if tool && block.get("url").is_none() => {
                match (block.get("data_b64"), block.get("data")) {
                    (Some(data), None) | (None, Some(data)) => data.as_str(),
                    _ => None,
                }
            }
            _ => None,
        }
        .map(str::trim)
        .ok_or(BAD)?;
        if raw.starts_with("https://") || raw.starts_with("http://") {
            if tool || raw.len() > 8192 || raw.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return Err(BAD);
            }
            let url = reqwest::Url::parse(raw).map_err(|_| BAD)?;
            if url.host().is_none() || url.password().is_some() || !url.username().is_empty() {
                return Err(BAD);
            }
            return Ok(Self::Remote(raw));
        }
        let data = if let Some(uri) = raw.strip_prefix("data:") {
            let (declared, encoded) = uri.split_once(";base64,").ok_or(BAD)?;
            if !declared.starts_with("image/") || declared.len() <= 6 || declared.len() > 128 {
                return Err(BAD);
            }
            encoded
        } else {
            raw
        };
        Ok(Self::Inline {
            mime: inspect(data)?,
            data,
        })
    }

    fn wire(self, endpoint: Endpoint) -> Result<Value, ResponseError> {
        let url = match self {
            Self::Inline { mime, data } => match endpoint {
                Endpoint::Gemini => {
                    return Ok(json!({"inline_data":{"mime_type":mime,"data":data}}))
                }
                Endpoint::Anthropic => {
                    return Ok(
                        json!({"type":"image","source":{"type":"base64","media_type":mime,"data":data}}),
                    )
                }
                _ => format!("data:{mime};base64,{data}"),
            },
            Self::Remote(url) => match endpoint {
                Endpoint::Gemini => return Err(BAD),
                Endpoint::Anthropic => {
                    return Ok(json!({"type":"image","source":{"type":"url","url":url}}))
                }
                _ => url.to_owned(),
            },
        };
        Ok(if endpoint == Endpoint::Responses {
            let mut part = json!({"type":"input_image","detail":"high"});
            part["image_url"] = url.into();
            part
        } else {
            let mut part = json!({"type":"image_url","image_url":{"detail":"high"}});
            part["image_url"]["url"] = url.into();
            part
        })
    }
}

#[derive(Default)]
pub(super) struct Budget {
    count: usize,
    bytes: usize,
    text: usize,
}

impl Budget {
    pub(super) fn image(
        &mut self,
        block: &Value,
        endpoint: Endpoint,
        tool: bool,
    ) -> Result<Value, ResponseError> {
        self.count += 1;
        if self.count > MAX_PARTS {
            return Err(BAD);
        }
        let media = Media::parse(block, tool)?;
        if let Media::Inline { data, .. } = media {
            self.bytes += data.len();
            if self.bytes > MAX_TOTAL {
                return Err(BAD);
            }
        }
        media.wire(endpoint)
    }

    fn sidecar(
        &mut self,
        block: &Value,
        id: &str,
        endpoint: Endpoint,
    ) -> Result<Value, ResponseError> {
        if id.is_empty()
            || block.get("origin").is_some_and(|v| v != "tool_result")
            || block.get("tool_call_id").is_some_and(|v| v != id)
            || block.get("tool_call_ids").is_some_and(
                |ids| !matches!(ids.as_array().map(Vec::as_slice),Some([only]) if only==id),
            )
        {
            return Err(BAD);
        }
        if matches!(
            block["type"].as_str(),
            Some("text" | "input_text" | "output_text")
        ) {
            let body = block["text"].as_str().ok_or(BAD)?;
            self.text += body.chars().take(MAX_DOCUMENT_CHARS + 1).count();
            if body.trim().is_empty() || self.text > MAX_DOCUMENT_CHARS {
                return Err(BAD);
            }
            return Ok(json!({"type":"text","text":body}));
        }
        self.image(block, endpoint, true)
    }
}

impl ToolCall {
    pub fn result_with_attachments(
        &self,
        output: &str,
        attachments: &[Value],
    ) -> Result<Value, ResponseError> {
        let mut result = self.result_message(output);
        if !attachments.is_empty() {
            if attachments.len() > MAX_PARTS || self.id.trim().is_empty() {
                return Err(BAD);
            }
            let mut budget = Budget::default();
            result["attachments"] = Value::Array(
                attachments
                    .iter()
                    .map(|part| budget.sidecar(part, &self.id, Endpoint::Cloud))
                    .collect::<Result<_, _>>()?,
            );
        }
        Ok(result)
    }
}

#[derive(Default)]
pub(super) struct ToolParts {
    budget: Budget,
    pub(super) images: Vec<Value>,
}

impl ToolParts {
    pub(super) fn collect(
        &mut self,
        raw: &Value,
        id: &str,
        endpoint: Endpoint,
        output: &mut String,
    ) -> Result<(), ResponseError> {
        let Some(value) = raw.get("attachments") else {
            return Ok(());
        };
        let items = value.as_array().ok_or(BAD)?;
        if items.len() > MAX_PARTS
            || (!items.is_empty()
                && (id.is_empty() || raw["tool_call_id"] != id || !raw["content"].is_string()))
        {
            return Err(BAD);
        }
        for part in items {
            let block = self.budget.sidecar(part, id, endpoint)?;
            if let Some(text) = block["text"].as_str() {
                if !output.is_empty() {
                    output.push_str("\n\n");
                }
                output.push_str(text);
            } else {
                self.images.push(block);
            }
        }
        Ok(())
    }
}

fn clean_text(text: &str) -> String {
    let mut output = String::new();
    let mut start = 0;
    let mut index = 0;
    let bytes = text.as_bytes();
    while let Some(delta) = text[index..].find(['d', 'D']) {
        index += delta;
        if !bytes[index..]
            .get(..5)
            .is_some_and(|s| s.eq_ignore_ascii_case(b"data:"))
        {
            index += 1;
            continue;
        }
        let head = &bytes[index + 5..];
        let Some(comma) = head.iter().take(128).position(|byte| *byte == b',') else {
            index += 5;
            continue;
        };
        if comma < 7
            || !head[comma - 7..comma].eq_ignore_ascii_case(b";base64")
            || !head[..comma - 7]
                .iter()
                .all(|c| c.is_ascii_alphanumeric() || b"/+._-;=".contains(c))
        {
            index += 5;
            continue;
        }
        output.push_str(&text[start..index]);
        output.push_str("[attachment omitted]");
        index += 5 + comma + 1;
        while index < bytes.len()
            && (bytes[index].is_ascii_alphanumeric() || b"+/=_-".contains(&bytes[index]))
        {
            index += 1;
        }
        start = index;
    }
    output.push_str(&text[start..]);
    output
}

fn durable(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(
            items
                .iter()
                .filter(|part| {
                    !matches!(
                        part["type"].as_str(),
                        Some(
                            "image"
                                | "image_url"
                                | "input_image"
                                | "input_file"
                                | "document"
                                | "file"
                        )
                    )
                })
                .map(durable)
                .collect(),
        ),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .filter_map(|(key, item)| match key.as_str() {
                    "attachments" | "image_b64" | "initial_image_b64" | "pending_image_b64"
                    | "data_b64" => None,
                    "data"
                        if value["type"] == "base64"
                            || value["mime_type"]
                                .as_str()
                                .is_some_and(|mime| mime.starts_with("image/")) =>
                    {
                        None
                    }
                    "id" | "tool_call_id" | "call_id" => Some((key.clone(), item.clone())),
                    _ => Some((key.clone(), durable(item))),
                })
                .collect(),
        ),
        Value::String(text) => Value::String(clean_text(text)),
        _ => value.clone(),
    }
}

pub fn without_attachments(history: &[Value]) -> Vec<Value> {
    history.iter().map(durable).collect()
}

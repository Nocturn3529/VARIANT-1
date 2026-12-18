use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    io::{self, Write},
};

pub(super) const REQUEST: usize = 256 * 1024;
pub(super) const REPLY: usize = 9 * 1024 * 1024;
const IMAGE: usize = 8 * 1024 * 1024;
const MALFORMED: &str = "Invalid desktop driver message.";

pub(super) struct Frame(Vec<u8>);

impl Write for Frame {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > REQUEST - self.0.len() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Frame {
    pub fn encode(id: u64, name: Option<&str>, args: &Value) -> Result<Vec<u8>> {
        let mut frame = Self(Vec::new());
        write!(frame, r#"{{"jsonrpc":"2.0","id":{id},"method":"#)?;
        if let Some(tool) = name {
            frame.write_all(br#""tools/call","params":{"name":"#)?;
            serde_json::to_writer(&mut frame, tool)?;
            frame.write_all(br#","arguments":"#)?;
        } else {
            frame.write_all(br#""initialize","params":"#)?;
        }
        serde_json::to_writer(&mut frame, args)?;
        if name.is_some() {
            frame.write_all(b"}")?;
        }
        frame.write_all(b"}\n")?;
        Ok(frame.0)
    }
}

fn preflight(bytes: &[u8]) -> Result<()> {
    let mut objects: Vec<Option<HashSet<String>>> = Vec::new();
    let mut index = 0;
    let mut items = 0usize;
    while index < bytes.len() {
        let start = index;
        let byte = bytes[index];
        index += 1;
        match byte {
            b'"' => {
                loop {
                    let ch = *bytes.get(index).context(MALFORMED)?;
                    index += 1;
                    if ch == b'"' {
                        break;
                    }
                    if ch == b'\\' {
                        index += 1;
                    }
                }
                let tail = bytes[index..].trim_ascii_start();
                if tail.first() == Some(&b':') {
                    ensure!(index - start <= 4096, MALFORMED);
                    let key: String = serde_json::from_slice(&bytes[start..index])
                        .ok()
                        .context(MALFORMED)?;
                    let names = objects
                        .last_mut()
                        .and_then(Option::as_mut)
                        .context(MALFORMED)?;
                    ensure!(
                        key != "$serde_json::private::Number" && names.insert(key),
                        MALFORMED
                    );
                }
            }
            b'{' | b'[' => {
                ensure!(objects.len() < 64, MALFORMED);
                objects.push((byte == b'{').then(HashSet::new));
                items += 1;
            }
            b'}' | b']' => {
                ensure!(
                    objects.pop().context(MALFORMED)?.is_some() == (byte == b'}'),
                    MALFORMED
                );
            }
            b',' => items += 1,
            _ => (),
        }
        ensure!(items <= 131072, MALFORMED);
    }
    ensure!(objects.is_empty(), MALFORMED);
    Ok(())
}

pub(super) fn parse(bytes: &[u8]) -> Result<Value> {
    preflight(bytes)?;
    let value: Value = serde_json::from_slice(bytes).ok().context(MALFORMED)?;
    ensure!(value.is_object(), MALFORMED);
    Ok(value)
}

fn image(data: &str) -> bool {
    let bare = data.trim_end_matches('=');
    !bare.is_empty()
        && data.len() <= IMAGE
        && data.len().is_multiple_of(4)
        && data.len() - bare.len() <= 2
        && bare
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/'))
}

pub(super) fn payload(mut reply: Value) -> Result<Value> {
    let failed = match reply.get("isError") {
        Some(value) => value.as_bool().context(MALFORMED)?,
        None => false,
    };
    let sent = reply
        .get("input_sent")
        .map(|v| v.as_bool().context(MALFORMED))
        .transpose()?;
    let fields = reply.as_object_mut().context(MALFORMED)?;
    let mut content = fields.remove("content").unwrap_or(Value::Null);
    ensure!(content.is_null() || content.is_array(), MALFORMED);
    let items = content.as_array().map(Vec::as_slice).unwrap_or_default();
    let mut structured = fields.remove("structuredContent").filter(Value::is_object);
    if structured.is_none() {
        for item in items.iter().filter(|item| item["type"] == "text") {
            let text = item["text"].as_str().unwrap_or_default().trim();
            if text.starts_with('{') {
                structured = Some(parse(text.as_bytes())?);
                break;
            }
        }
    }
    let mut value = structured.unwrap_or(reply);
    let refused = matches!(value["effect"].as_str(), Some("refused" | "none"));
    if refused {
        ensure!(
            sent != Some(true) && value.get("input_sent").is_none_or(|v| v == false),
            MALFORMED
        );
    }
    if failed {
        ensure!(
            refused,
            "Desktop driver failed without confirming the outcome."
        );
        return Ok(json!({"ok":false,"effect":"refused"}));
    }
    if let Some(item) = content
        .as_array_mut()
        .into_iter()
        .flatten()
        .find(|i| i["type"] == "image" && i["data"].as_str().is_some_and(|s| !s.is_empty()))
    {
        let data = item["data"].as_str().context(MALFORMED)?;
        ensure!(image(data), MALFORMED);
        let mime = item["mimeType"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("image/png")
            .to_owned();
        let fields = value.as_object_mut().context(MALFORMED)?;
        fields
            .entry("_image_base64")
            .or_insert_with(|| item["data"].take());
        fields
            .entry("_image_mime_type")
            .or_insert_with(|| Value::from(mime));
    }
    for field in ["_image_base64", "screenshot_base64", "image_base64"] {
        if let Some(raw) = value.get(field).filter(|v| !v.is_null()) {
            let data = raw.as_str().context(MALFORMED)?;
            ensure!(data.is_empty() || image(data), MALFORMED);
        }
    }
    Ok(value)
}

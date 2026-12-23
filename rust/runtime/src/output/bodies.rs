use super::{byte_count, canonical, string, Output};
use anyhow::Result;
use base64::{engine::general_purpose::STANDARD, read::DecoderReader};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::borrow::Cow;
use std::io::{self, Read, Write};
use variant1_kernel_supervisor::bridge::canonicalize;

const PREFERENCE: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/webp",
    "image/gif",
    "image/svg+xml",
    "text/markdown",
    "application/json",
    "text/plain",
    "text/html",
];

struct DisplayJson;

impl serde_json::ser::Formatter for DisplayJson {
    fn begin_array_value<W: Write + ?Sized>(&mut self, out: &mut W, first: bool) -> io::Result<()> {
        if first {
            Ok(())
        } else {
            out.write_all(b", ")
        }
    }

    fn begin_object_key<W: Write + ?Sized>(&mut self, out: &mut W, first: bool) -> io::Result<()> {
        self.begin_array_value(out, first)
    }

    fn begin_object_value<W: Write + ?Sized>(&mut self, out: &mut W) -> io::Result<()> {
        out.write_all(b": ")
    }
}

fn inline_text(data: &Value) -> Result<String> {
    if let Some(text) = data.as_str() {
        return Ok(text.to_owned());
    }
    let mut value = data.clone();
    canonicalize(&mut value)?;
    let mut bytes = Vec::new();
    value.serialize(&mut serde_json::Serializer::with_formatter(
        &mut bytes,
        DisplayJson,
    ))?;
    Ok(String::from_utf8(bytes)?)
}

impl Output {
    fn omitted(&mut self, encoding: &str, bytes: usize, reason: &str) -> Value {
        self.bounds.dropped_bytes += bytes;
        self.bounds.dropped_bodies += 1;
        json!({"storage":"omitted", "encoding":encoding, "bytes":bytes, "reason":reason})
    }

    pub(super) fn body(
        &mut self,
        value: &Value,
        media_type: &str,
        kind: &str,
        binary: bool,
    ) -> Result<Value> {
        let limit = self.limits.max_artifact_bytes.max(1).min(
            self.limits
                .max_cell_artifact_bytes
                .saturating_sub(self.bounds.artifact),
        );
        let (encoding, raw) = if binary {
            let Some(encoded) = value.as_str() else {
                return Ok(self.omitted("binary", 0, "invalid_base64"));
            };
            let mut decoder = DecoderReader::new(encoded.as_bytes(), &STANDARD);
            let mut bytes = Vec::new();
            if decoder
                .by_ref()
                .take((limit as u64).saturating_add(1))
                .read_to_end(&mut bytes)
                .is_err()
            {
                return Ok(self.omitted("binary", 0, "invalid_base64"));
            }
            if bytes.len() > limit {
                return Ok(match io::copy(&mut decoder, &mut io::sink()) {
                    Ok(count) => {
                        self.omitted("binary", bytes.len() + count as usize, "artifact_limit")
                    }
                    Err(_) => self.omitted("binary", 0, "invalid_base64"),
                });
            }
            ("binary", Cow::Owned(bytes))
        } else if let Some(text) = value.as_str() {
            ("utf-8", Cow::Borrowed(text.as_bytes()))
        } else {
            ("json", Cow::Owned(canonical(value.clone())?))
        };
        let bytes = raw.len();
        if !binary
            && bytes <= self.limits.max_mime_bytes.max(1)
            && bytes
                <= self
                    .limits
                    .max_cell_bytes
                    .saturating_sub(self.bounds.inline)
        {
            self.bounds.inline += bytes;
            return Ok(json!({"storage":"inline","encoding":encoding,"bytes":bytes,"data":value}));
        }
        if bytes > limit {
            return Ok(self.omitted(encoding, bytes, "artifact_limit"));
        }
        if self.scope.trim().is_empty() {
            return Ok(self.omitted(encoding, bytes, "artifact_store_unavailable"));
        }
        let artifact_ref = match self.store.put_bytes(&raw, media_type, kind, &self.scope) {
            Ok(key) => key,
            Err(_) => {
                self.samples.dropped(bytes);
                return Ok(self.omitted(encoding, bytes, "artifact_write_failed"));
            }
        };
        self.bounds.artifact += bytes;
        let digest = artifact_ref.trim_start_matches("artifact://sha256/");
        let artifact = json!({"ref":artifact_ref, "sha256":digest, "bytes":bytes,
            "media_type":media_type, "kind":kind, "scope":self.scope});
        let index = self.receipts.len();
        if index < self.limits.max_events.saturating_mul(34) {
            self.receipts
                .entry(artifact_ref)
                .or_insert_with(|| (index, artifact.clone()));
        }
        Ok(json!({"storage":"artifact", "encoding":encoding, "bytes":bytes,"artifact":artifact}))
    }

    pub(super) fn display(&mut self, event: &Value, kind: &str, position: u64) -> Result<Value> {
        let durable = match kind {
            "result" => "execute_result",
            "display" => "display_data",
            _ => "update_display_data",
        };
        let mut bundle = Map::new();
        if let Some(data) = event["data"].as_object() {
            for (index, (media, value)) in data.iter().enumerate() {
                if index >= 32 {
                    self.bounds.dropped_bodies += 1;
                    self.bounds.dropped_bytes += byte_count(value)?;
                    continue;
                }
                let media: String = media.trim().chars().take(256).collect();
                if media.is_empty() {
                    continue;
                }
                let binary = matches!(
                    media.to_ascii_lowercase().as_str(),
                    "application/pdf" | "image/gif" | "image/jpeg" | "image/png" | "image/webp"
                );
                let body = self.body(value, &media, "kernel_display_body", binary)?;
                bundle.insert(media, body);
            }
        }
        let empty = json!({});
        let metadata = event
            .get("metadata")
            .filter(|v| v.is_object())
            .unwrap_or(&empty);
        let display_id: String = string(&event["display_id"]).chars().take(512).collect();
        let transient = if display_id.is_empty() {
            empty.clone()
        } else {
            json!({"display_id":display_id})
        };
        let metadata = self.body(
            metadata,
            "application/json",
            "kernel_display_metadata",
            false,
        )?;
        let transient = self.body(
            &transient,
            "application/json",
            "kernel_display_transient",
            false,
        )?;
        let preferred = PREFERENCE
            .iter()
            .copied()
            .find(|key| bundle.contains_key(*key))
            .or_else(|| bundle.keys().next().map(String::as_str));
        if let Some(media) = preferred {
            let descriptor = &bundle[media];
            let mut text = match string(&descriptor["storage"]) {
                "artifact" => format!(
                    "[{media} retained as {}]\n",
                    string(&descriptor["artifact"]["ref"])
                ),
                "inline" => {
                    let mut text = inline_text(&descriptor["data"])?;
                    if !text.is_empty() && media != "text/plain" {
                        text.push('\n');
                    }
                    text
                }
                _ => String::new(),
            };
            if text.is_empty() {
                let reason = descriptor["reason"]
                    .as_str()
                    .unwrap_or("output unavailable");
                text = format!("[{media} {reason}]\n");
            }
            self.admit(
                position,
                &text,
                descriptor,
                &display_id,
                kind == "update_display",
                false,
            );
        }
        let mut row = json!({
            "type":durable, "metadata":metadata, "transient":transient,
        });
        row["data"] = Value::Object(bundle);
        if !display_id.is_empty() {
            row["display_id"] = display_id.into();
        }
        if kind == "result" {
            row["execution_count"] = event["execution_count"].as_i64().unwrap_or_default().into();
        }
        Ok(row)
    }
}

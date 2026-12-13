use crate::artifacts::{canonical, ArtifactStore};
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

mod bodies;
mod projection;
use projection::Samples;

pub const OUTPUT_EVENT_SCHEMA: &str = "variant1.kernel-output-events.v1";
const NAMESPACE: &str = "variant1.kernel-namespace-delta.v1";
const CONTROL: &str = "variant1.kernel-execution-control.v1";
const TEXT: &str = "text/plain; charset=utf-8";

#[derive(Clone, Copy, Debug)]
pub struct OutputLimits {
    pub max_message_bytes: usize,
    pub max_cell_bytes: usize,
    pub max_events: usize,
    pub max_mime_bytes: usize,
    pub max_artifact_bytes: usize,
    pub max_cell_artifact_bytes: usize,
}

impl Default for OutputLimits {
    fn default() -> Self {
        Self {
            max_message_bytes: 256 * 1024,
            max_cell_bytes: 512 * 1024,
            max_events: 256,
            max_mime_bytes: 256 * 1024,
            max_artifact_bytes: 8 * 1024 * 1024,
            max_cell_artifact_bytes: 16 * 1024 * 1024,
        }
    }
}

impl OutputLimits {
    fn tail_events(&self) -> usize {
        (self.max_events / 4).max(usize::from(self.max_events != 0))
    }

    fn tail_bytes(&self) -> usize {
        if self.max_events == 1 {
            self.max_cell_bytes
        } else {
            self.max_cell_bytes / 4
        }
    }
}

struct Event {
    position: u64,
    content: Value,
    inline: usize,
    retained: usize,
}

#[derive(Default)]
struct Bounds {
    inline: usize,
    artifact: usize,
    dropped_bytes: usize,
    dropped_events: usize,
    dropped_bodies: usize,
    worker_dropped: u64,
    stale: usize,
}

pub struct Output {
    store: Arc<ArtifactStore>,
    scope: String,
    limits: OutputLimits,
    position: u64,
    events: Vec<Event>,
    receipts: BTreeMap<String, (usize, Value)>,
    bounds: Bounds,
    samples: Samples,
    error_name: String,
    error_value: String,
    namespace: Value,
    inventory: Option<Vec<String>>,
    inventory_omitted: u64,
    terminate: bool,
    terminal: String,
    diagnostics: Vec<String>,
}

fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn byte_count(value: &Value) -> Result<usize> {
    match value.as_str() {
        Some(text) => Ok(text.len()),
        None => Ok(canonical(value.clone())?.len()),
    }
}

fn remove_ansi(line: &str) -> String {
    let mut text = String::new();
    let mut rest = line;
    while let Some((prefix, next)) = rest.split_once("\x1b[") {
        text.push_str(prefix);
        let bytes = next.as_bytes();
        let mut index = 0;
        while matches!(bytes.get(index), Some(b'0'..=b'?')) {
            index += 1;
        }
        while matches!(bytes.get(index), Some(b' '..=b'/')) {
            index += 1;
        }
        if matches!(bytes.get(index), Some(b'@'..=b'~')) {
            rest = &next[index + 1..];
        } else {
            text.push_str("\x1b[");
            rest = next;
        }
    }
    text.push_str(rest);
    text
}

impl Output {
    pub fn new(artifacts: Arc<ArtifactStore>, chat_id: &str) -> Self {
        Self::with_limits(artifacts, chat_id, OutputLimits::default())
    }

    pub fn with_limits(artifacts: Arc<ArtifactStore>, chat_id: &str, limits: OutputLimits) -> Self {
        Self {
            store: artifacts,
            scope: chat_id.to_owned(),
            limits,
            position: 0,
            events: Vec::new(),
            receipts: BTreeMap::new(),
            bounds: Bounds::default(),
            samples: Samples::default(),
            error_name: String::new(),
            error_value: String::new(),
            namespace: json!({}),
            inventory: None,
            inventory_omitted: 0,
            terminate: false,
            terminal: String::new(),
            diagnostics: Vec::new(),
        }
    }

    pub fn error_name(&self) -> &str {
        &self.error_name
    }

    pub fn error_value(&self) -> &str {
        &self.error_value
    }

    pub fn diagnostic_tail(&self) -> String {
        let text = self.diagnostics.join("\n");
        let start = text.char_indices().rev().nth(3999).map_or(0, |(i, _)| i);
        text[start..].trim().to_owned()
    }

    pub fn stale(&mut self) {
        self.bounds.stale += 1;
    }

    pub fn namespace_inventory(&self) -> (Option<&[String]>, u64) {
        (self.inventory.as_deref(), self.inventory_omitted)
    }

    fn namespace(&mut self, content: &Value) {
        if content["schema"] != NAMESPACE {
            return;
        }
        let names = |field: &str| {
            let mut out = Vec::new();
            for value in content[field].as_array().into_iter().flatten().take(12) {
                let name: String = string(value).chars().take(128).collect();
                if !name.is_empty() && !out.contains(&name) {
                    out.push(name);
                }
            }
            out
        };
        self.namespace = json!({
            "schema": NAMESPACE,
            "updated": names("updated"), "retained": names("retained"),
            "updated_omitted": content["updated_omitted"].as_u64().unwrap_or_default(),
            "retained_omitted": content["retained_omitted"].as_u64().unwrap_or_default(),
        });
        if let Some(inventory) = content["inventory"].as_array() {
            let mut unique = Vec::new();
            for name in inventory.iter().take(500).filter_map(Value::as_str) {
                let mut chars = name.chars();
                if name.len() <= 512
                    && name.chars().count() <= 128
                    && chars.next().is_some_and(char::is_alphabetic)
                    && chars.all(|c| c == '_' || c.is_alphanumeric())
                    && !unique.iter().any(|s| s == name)
                {
                    unique.push(name.to_owned());
                }
            }
            self.inventory = Some(unique);
            self.inventory_omitted = content["inventory_omitted"].as_u64().unwrap_or_default();
        }
    }

    fn slot(&mut self, event: &Value, position: u64) -> Result<Option<usize>> {
        let index = self.events.partition_point(|row| row.position <= position);
        let cap = self.limits.max_events;
        if self.events.len() < cap {
            return Ok(Some(index));
        }
        self.bounds.dropped_events += 1;
        let mut victim = cap - self.limits.tail_events();
        if cap > 0 && event["type"] == "clear_output" && index >= victim {
            victim = victim.min(index.saturating_sub(1));
        } else if cap > 1 && index != victim {
            let existing = victim - usize::from(index < victim);
            if self.events[existing].content["type"] == "clear_output"
                && !self.events[existing + 1..]
                    .iter()
                    .any(|r| r.content["type"] == "clear_output")
            {
                victim = usize::from(existing == 0);
            }
        }
        let replace_only_slot = cap == 1 && event["type"] == "clear_output";
        if cap == 0 || (index == victim && !replace_only_slot) {
            self.bounds.dropped_bytes += byte_count(event.get("text").unwrap_or(event))?;
            return Ok(None);
        }
        let removed = self.events.remove(victim - usize::from(index < victim));
        self.bounds.inline -= removed.inline;
        self.bounds.dropped_bytes += removed.retained;
        Ok(Some(index - usize::from(index > victim)))
    }

    pub fn push(&mut self, event: &Value) -> Result<()> {
        let kind = string(&event["type"]);
        let content = &event["content"];
        match kind {
            "namespace_delta" => {
                self.namespace(content);
                return Ok(());
            }
            "execution_control" if content["schema"] == CONTROL => {
                self.terminate = content["terminate"].as_bool().unwrap_or(false);
                self.terminal = string(&content["observation"]).chars().take(4000).collect();
                return Ok(());
            }
            "diagnostic" => {
                if self.diagnostics.len() == 32 {
                    self.diagnostics.remove(0);
                }
                let message = event["message"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| string(&event["code"]));
                self.diagnostics.push(message.chars().take(500).collect());
                return Ok(());
            }
            "stdout" | "stderr" | "result" | "display" | "update_display" | "clear_output"
            | "error" => (),
            _ => return Ok(()),
        }
        let position = event["output_position"]
            .as_u64()
            .filter(|&n| n > 0)
            .unwrap_or_else(|| self.position.saturating_add(1));
        self.position = self.position.max(position);
        let stream = matches!(kind, "stdout" | "stderr");
        let text = string(&event["text"]);
        if stream {
            self.bounds.worker_dropped = self
                .bounds
                .worker_dropped
                .saturating_add(event["worker_dropped_bytes"].as_u64().unwrap_or_default());
            if text.is_empty() {
                return Ok(());
            }
        }
        let Some(index) = self.slot(event, position)? else {
            if stream {
                self.admit(
                    position,
                    text,
                    &Value::Null,
                    "",
                    false,
                    event["deferred"] == true,
                );
            } else {
                self.samples.dropped(byte_count(event)?);
            }
            return Ok(());
        };
        let (inline_before, artifact_before) = (self.bounds.inline, self.bounds.artifact);
        let row = match kind {
            "stdout" | "stderr" => {
                let body = self.body(&event["text"], TEXT, "kernel_stream_body", false)?;
                self.admit(position, text, &body, "", false, event["deferred"] == true);
                json!({"type":"stream", "name":kind, "body":body})
            }
            "clear_output" => json!({"type":"clear_output", "wait":event["wait"] == true}),
            "error" => self.error(event, position)?,
            _ => self.display(event, kind, position)?,
        };
        let inline = self.bounds.inline - inline_before;
        self.events.insert(
            index,
            Event {
                position,
                content: row,
                inline,
                retained: inline + self.bounds.artifact - artifact_before,
            },
        );
        Ok(())
    }

    fn error(&mut self, event: &Value, position: u64) -> Result<Value> {
        let name = event["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("ExecutionError");
        let message = string(&event["message"]);
        self.error_name = name.chars().take(512).collect();
        self.error_value =
            message[..message.floor_char_boundary(self.limits.max_message_bytes)].to_owned();
        let lines = event["traceback"].as_array().map_or(&[][..], Vec::as_slice);
        let trace: Vec<_> = lines[lines.len().saturating_sub(24)..]
            .iter()
            .map(|line| remove_ansi(string(line)))
            .collect();
        let mut rendered = trace.join("\n");
        if rendered.is_empty() {
            rendered = format!("{name}: {message}");
        }
        rendered.push('\n');
        let ename = self.body(&json!(name), TEXT, "kernel_error_body", false)?;
        let evalue = self.body(&json!(message), TEXT, "kernel_error_body", false)?;
        let traceback = self.body(
            &json!(trace),
            "application/json",
            "kernel_error_traceback",
            false,
        )?;
        self.admit(position, &rendered, &traceback, "", false, false);
        Ok(json!({"type":"error", "ename":ename, "evalue":evalue, "traceback":traceback}))
    }

    pub(crate) fn artifact_bytes(&self) -> u64 {
        self.bounds.artifact as u64
    }

    pub fn evidence(&self) -> Value {
        let events: Vec<_> = self
            .events
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let mut content = row.content.clone();
                content["sequence"] = (index + 1).into();
                content
            })
            .collect();
        json!({
            "schema": OUTPUT_EVENT_SCHEMA, "events": events, "namespace_delta": self.namespace,
            "bounds": {
                "inline_bytes":self.bounds.inline, "artifact_bytes":self.bounds.artifact,
                "dropped_bytes":self.bounds.dropped_bytes, "admitted_events":self.events.len(),
                "dropped_events":self.bounds.dropped_events, "dropped_bodies":self.bounds.dropped_bodies,
                "worker_dropped_bytes":self.bounds.worker_dropped, "stale_events":self.bounds.stale,
            }
        })
    }
}

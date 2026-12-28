mod outputs;

use super::{receipts::changes::Receipt, ToolRuntime};
use crate::{artifacts::ArtifactStore, kernel::changes::Cell};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, path::Path};

pub(super) use outputs::saved_artifact;
pub const MAX_ITEMS: usize = 64;

pub struct TurnScope<'a> {
    pub chat: &'a str,
    pub run: &'a str,
    pub conversation: &'a str,
    pub branch: &'a str,
    pub revision: u64,
    pub project: Option<&'a Path>,
}

pub struct TurnCall {
    pub call: String,
    pub execution: String,
    pub python: bool,
    pub status: &'static str,
    pub preview: Option<String>,
}

struct Report<'a> {
    scope: &'a TurnScope<'a>,
    artifacts: &'a ArtifactStore,
    journal: &'a Path,
    items: Vec<Value>,
    paths: HashSet<String>,
    patches: HashSet<String>,
    bytes: usize,
    blobs: u64,
    truncated: bool,
}

fn digest(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f'))
}

fn artifact(reference: &str) -> bool {
    reference
        .strip_prefix("artifact://sha256/")
        .is_some_and(digest)
}

fn public_preview(saved: Option<&str>, text: &Value) -> Option<String> {
    let saved = saved?;
    if saved.is_empty()
        || saved.chars().count() > 800
        || saved != crate::display::text(text, 800, true)
    {
        return None;
    }
    let preview = saved.replace("\r\n", "\n");
    let unsafe_display = preview.chars().any(|c| {
        (c.is_control() && !matches!(c, '\n' | '\t'))
            || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    });
    (!unsafe_display).then_some(preview)
}

fn rank(item: &Value) -> u8 {
    match item["status"].as_str() {
        Some("unknown_effect") => 0,
        Some("pending") => 1,
        _ if item["kind"] == "patch" || item["kind"] == "artifact" => 2,
        _ if item["kind"] == "check" => 3,
        _ if item["kind"] == "cell" => 4,
        _ => 5,
    }
}

impl Report<'_> {
    fn row(&self, key: &str, kind: &str, status: &str, label: &str) -> Value {
        let identity = json!([
            self.scope.chat,
            self.scope.branch,
            self.scope.run,
            kind,
            key
        ]);
        let id = format!("{:x}", Sha256::digest(identity.to_string()));
        json!({"id":id,"kind":kind,"status":status,"label":label})
    }

    fn earlier(&self, cell: &Cell) -> bool {
        cell.revision != self.scope.revision || self.scope.project.is_some_and(|p| p != cell.root)
    }

    fn result(&mut self, cell: &Cell) -> Option<Value> {
        if !artifact(&cell.result) {
            return None;
        }
        let size = self
            .artifacts
            .stat(&cell.result, Some(self.scope.chat), false)
            .ok()?
            .bytes;
        if size > self.blobs.min(512 * 1024) {
            return None;
        }
        self.blobs -= size;
        let bytes = self
            .artifacts
            .read_bytes_bounded(&cell.result, self.scope.chat, size)
            .ok()?;
        let value: Value = serde_json::from_slice(&bytes).ok()?;
        (value["schema"] == "variant1.kernel-execution.v1"
            && value["chat_id"] == self.scope.chat
            && value["execution_id"] == cell.execution
            && value["kernel_generation"] == cell.generation
            && value["status"] == cell.status
            && value["execution_count"].as_u64().unwrap_or_default() == cell.count)
            .then_some(value)
    }

    fn cell(&mut self, call: &TurnCall, cell: Option<&Cell>) {
        let Some(cell) = cell else {
            let label = if call.python {
                "Python dispatch"
            } else {
                "Tool dispatch"
            };
            let mut row = self.row(&call.call, "tool", call.status, label);
            row["verification"] = "unverified".into();
            self.items.push(row);
            return;
        };
        let status = match (call.status, cell.status.as_str()) {
            ("unknown_effect", _) | (_, "unknown_effect") => "unknown_effect",
            ("pending", _) => "pending",
            ("ok", "ok") => "ok",
            ("cancelled" | "error", "cancelled") => "cancelled",
            ("error", "error" | "timeout" | "timed_out" | "kernel_died" | "interrupted") => "error",
            _ => "unknown_effect",
        };
        let mut row = self.row(&call.call, "cell", status, "Python cell");
        row["sequence"] = cell.sequence.into();
        row["generation"] = cell.generation.into();
        if cell.count > 0 {
            row["execution_count"] = cell.count.into()
        }
        let earlier = self.earlier(cell);
        row["verification"] = if earlier { "earlier" } else { "unverified" }.into();
        if let Some(result) = self.result(cell) {
            row["artifact_ref"] = cell.result.clone().into();
            if !earlier {
                row["verification"] = "current".into()
            }
            if let Some(preview) = public_preview(call.preview.as_deref(), &result["text"]) {
                row["result_preview"] = preview.into();
            }
            for item in result["artifacts"]
                .as_array()
                .into_iter()
                .flatten()
                .take(MAX_ITEMS + 1)
            {
                if self.items.len() >= MAX_ITEMS {
                    self.truncated = true;
                    break;
                }
                let Some(reference) = item["ref"].as_str().filter(|r| artifact(r)) else {
                    continue;
                };
                if reference.strip_prefix("artifact://sha256/") != item["sha256"].as_str()
                    || item["scope"] != self.scope.chat
                {
                    continue;
                }
                let key = format!("{}:{reference}", cell.sequence);
                self.blob(&key, reference, earlier);
            }
        }
        self.items.push(row);
    }

    fn receipt(&mut self, receipt: &Receipt, cell: Option<&Cell>) {
        let data = &receipt.metadata;
        let status = receipt.status;
        let mut row = match receipt.capability.as_str() {
            "apply_patch" if status == "ok" => {
                if let Some(c) = cell {
                    if self.patch(receipt, c) {
                        return;
                    }
                }
                let mut row = self.row(
                    &receipt.id,
                    "tool",
                    "unknown_effect",
                    "Patch receipt unconfirmed",
                );
                row["verification"] = "unverified".into();
                row
            }
            "run_command"
                if data["schema"] == "variant1.command-exit.v1"
                    && data["exit_code"]
                        .as_i64()
                        .is_some_and(|code| i32::try_from(code).is_ok())
                    && cell.is_some() =>
            {
                let label = if data["check"] == true {
                    "Command check"
                } else {
                    "Command exit"
                };
                let state = if status == "ok" && data["exit_code"] != 0 {
                    "error"
                } else {
                    status
                };
                let mut row = self.row(&receipt.id, "check", state, label);
                row["exit_code"] = data["exit_code"].clone();
                row
            }
            "artifacts" | "remote_handle_dispatch"
                if status == "ok" && data["schema"] == "variant1.saved-artifact.v1" =>
            {
                if let Some(c) = cell {
                    self.export(receipt, c)
                }
                return;
            }
            _ if status == "ok" => return,
            _ => {
                let label = match receipt.capability.as_str() {
                    "apply_patch" => "File patch",
                    "run_command" => "Command",
                    "artifacts" => "Artifact operation",
                    "read_file" | "grep" | "glob" => "File lookup",
                    _ => "Tool call",
                };
                self.row(&receipt.id, "tool", status, label)
            }
        };
        if cell.is_some_and(|c| self.earlier(c)) {
            row["verification"] = "earlier".into()
        }
        self.items.push(row);
    }
}

impl ToolRuntime {
    pub fn turn_changes(
        &self,
        scope: &TurnScope<'_>,
        calls: &[TurnCall],
    ) -> Result<(Vec<Value>, bool)> {
        ensure!(
            calls.len() <= MAX_ITEMS + 1
                && [scope.chat, scope.branch, scope.run, scope.conversation]
                    .iter()
                    .all(|s| !s.is_empty()),
            "invalid turn scope"
        );
        let cells = self.0.manager.turn_cells(
            scope.chat,
            scope.run,
            scope.conversation,
            scope.branch,
            MAX_ITEMS + 1,
        )?;
        let (receipts, shortened) = self.0.receipts.turn_receipts(scope)?;
        let mut report = Report {
            scope,
            artifacts: &self.0.artifacts,
            journal: &self.0.journal,
            items: Vec::new(),
            paths: HashSet::new(),
            patches: HashSet::new(),
            bytes: 16 * 1024 * 1024,
            blobs: 8 * 1024 * 1024,
            truncated: shortened || calls.len() > MAX_ITEMS || cells.len() > MAX_ITEMS,
        };
        for receipt in &receipts {
            if !calls
                .iter()
                .any(|c| c.python && c.call == receipt.call && c.execution == receipt.execution)
            {
                report.truncated = true;
                continue;
            }
            let cell = cells.iter().find(|c| {
                c.call == receipt.call
                    && c.execution == receipt.execution
                    && c.generation == receipt.generation
            });
            report.receipt(receipt, cell);
        }
        for call in calls.iter().take(MAX_ITEMS) {
            let cell = cells
                .iter()
                .find(|c| call.python && c.call == call.call && c.execution == call.execution);
            report.cell(call, cell);
        }
        ensure!(
            !self.0.manager.is_tombstoned(scope.chat)?,
            "turn no longer available"
        );
        report.items.sort_by_key(rank);
        report.truncated |= report.items.len() > MAX_ITEMS;
        report.items.truncate(MAX_ITEMS);
        Ok((report.items, report.truncated))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_changes_previews_preserve_tables_and_omit_display_controls_or_disputed_text() {
        let table = "value\ttotal\r\nA\t7";
        assert_eq!(
            public_preview(Some(table), &json!(table)).as_deref(),
            Some("value\ttotal\nA\t7")
        );
        for text in [
            "old\rnew",
            "color\u{1b}[0m",
            "hidden\u{202e}data",
            "password=fixture",
        ] {
            assert!(public_preview(Some(text), &json!(text)).is_none());
        }
        assert!(public_preview(Some("old"), &json!("new")).is_none());
        assert!(public_preview(None, &json!("new")).is_none());
    }
}

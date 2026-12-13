use super::{Catalog, ToolRuntime};
use crate::bridge::InvokeHandler;
use crate::kernel::CellRequest;
use anyhow::{bail, ensure, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub fn worker_runtime_id(source: &str, key: &str) -> Result<String> {
    let key = key.trim();
    ensure!(
        !key.is_empty() && !key.contains('\0') && key.len() <= 8192,
        "invalid worker key"
    );
    match source {
        "automation" => {
            let mut clean = String::new();
            let mut separated = false;
            for ch in key.chars() {
                if ch.is_ascii_alphanumeric() || "._-".contains(ch) {
                    clean.push(ch);
                    separated = false;
                } else if !separated {
                    clean.push('-');
                    separated = true;
                }
            }
            let prefix = "worker:automation:";
            let mut clean = clean.trim_matches(['-', '.']).to_string();
            if clean.is_empty() {
                clean = "default".to_owned();
            }
            if prefix.len() + clean.len() > 240 {
                let hash = format!("{:x}", Sha256::digest(key.as_bytes()));
                clean.truncate(219 - prefix.len());
                clean.push('-');
                clean.push_str(&hash[..20]);
            }
            Ok(format!("{prefix}{clean}"))
        }
        "child" => {
            ensure!(
                key.starts_with("childchat_")
                    && key.len() > "childchat_".len()
                    && key.len() <= 240
                    && key
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c)),
                "invalid child worker identity"
            );
            Ok(key.to_owned())
        }
        _ => bail!("unsupported noninteractive worker source"),
    }
}

pub(super) fn interactive(chat: &str) -> Result<()> {
    ensure!(
        !chat.starts_with("worker:") && !chat.starts_with("childchat_"),
        "headless runtime requires its assigned worker"
    );
    Ok(())
}

pub(super) fn allowed(row: &Value) -> bool {
    matches!(
        row["alias"].as_str(),
        Some("read_file" | "glob" | "grep" | "run_command" | "artifacts" | "web_search" | "skills")
    )
}

impl ToolRuntime {
    fn restricted(&self, chat: &str, source: &str, key: &str) -> Result<&Catalog> {
        ensure!(
            !self.0.closing.load(std::sync::atomic::Ordering::Acquire),
            "tool runtime closed"
        );
        ensure!(
            worker_runtime_id(source, key)? == chat,
            "worker does not own this runtime"
        );
        ensure!(!self.0.manager.is_tombstoned(chat)?, "tool chat retired");
        self.0.receipts.bind_worker(chat, source, key.trim())?;
        Ok(if source == "child" {
            self.0.child.as_ref().unwrap_or(&self.0.headless)
        } else {
            &self.0.headless
        })
    }

    pub fn select_worker(
        &self,
        chat_id: &str,
        category: &str,
        source: &str,
        key: &str,
    ) -> Result<Value> {
        self.restricted(chat_id, source, key)?
            .select(chat_id, category)
    }

    pub fn prepare_worker(
        &self,
        request: &mut CellRequest,
        category: &str,
        source: &str,
        key: &str,
    ) -> Result<Arc<dyn InvokeHandler>> {
        let catalog = self.restricted(&request.chat_id, source, key)?;
        self.prepare_in(request, category, catalog, Some(source))
    }
}

use super::{headless, Catalog, ToolRuntime};
use crate::kernel::CatalogEdit;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::Ordering;

impl ToolRuntime {
    pub fn web_search_available(web_search: &Value) -> bool {
        web_search["providers"].as_array().is_some_and(|providers| {
            providers.iter().any(|row| {
                row["id"].is_string()
                    && row["id"] == web_search["provider"]
                    && row["available"] == true
            })
        })
    }

    fn interactive_catalog(&self, chat: &str) -> Result<&Catalog> {
        headless::interactive(chat)?;
        ensure!(
            !chat.trim().is_empty() && chat.trim() == chat && !chat.contains('\0'),
            "invalid chat identifier"
        );
        ensure!(
            !self.0.closing.load(Ordering::Acquire),
            "tool runtime closed"
        );
        ensure!(!self.0.manager.is_tombstoned(chat)?, "tool chat retired");
        Ok(&self.0.catalog)
    }

    pub fn child_inspection(
        &self,
        work: &rusqlite::Connection,
        chat: &str,
        child: &str,
        limit: usize,
    ) -> Result<Value> {
        let mut snapshot = self
            .interactive_catalog(chat)?
            .child_inspection(work, chat, child, limit)?;
        if !child.is_empty() {
            let item = &snapshot["children"][0];
            if item["cleanup"].is_null() && item["parent_chat_id"] == chat {
                if let Ok(Some(receipts)) = self.0.receipts.child_activity(work, chat, item, limit)
                {
                    snapshot["native_receipts"] = receipts;
                }
            }
        }
        Ok(snapshot)
    }

    pub fn catalog_status(&self, chat: &str) -> Result<Value> {
        let mut status = self.interactive_catalog(chat)?.peek(chat)?;
        status["control_generation"] = self.0.manager.catalog_generation(chat)?.into();
        status["idle_reset_supported"] = (status["source"] == "native"
            && status["rebase_required"] == false
            && status["catalog_release_id"] == status["current_catalog_release_id"])
            .into();
        Ok(status)
    }

    pub fn catalog_prompt(&self, chat: &str, query: &str, allow_auto_mount: bool) -> Result<Value> {
        let catalog = self.interactive_catalog(chat)?;
        let generation = self.0.manager.generation(chat)?;
        catalog.runtime_prompt_projection(chat, generation, query, allow_auto_mount)
    }

    pub fn catalog_top_k(&self, chat: &str, query: &str, width: usize) -> Result<Value> {
        self.interactive_catalog(chat)?
            .peek_top_k(chat, query, width)
    }

    pub fn catalog_reset(
        &self,
        chat: &str,
        generation: u64,
        expected_release: &str,
        expected_revision: u64,
    ) -> Result<Value> {
        let catalog = self.interactive_catalog(chat)?;
        self.0
            .manager
            .edit_idle_catalog(chat, generation, CatalogEdit::Reset, || {
                catalog.reset_checked(chat, generation, expected_release, expected_revision)
            })
    }

    pub fn catalog_rebase(
        &self,
        chat: &str,
        generation: u64,
        expected_release: &str,
        expected_revision: u64,
        target_release: &str,
    ) -> Result<Value> {
        self.catalog_rebase_checked(
            chat,
            generation,
            expected_release,
            expected_revision,
            target_release,
            "stale_catalog_release",
        )
    }

    pub fn catalog_rebase_checked(
        &self,
        chat: &str,
        generation: u64,
        expected_release: &str,
        expected_revision: u64,
        target_release: &str,
        expected_reason: &str,
    ) -> Result<Value> {
        let catalog = self.interactive_catalog(chat)?;
        ensure!(
            catalog.release_id() == target_release,
            "stale catalog target"
        );
        self.0
            .manager
            .edit_idle_catalog(chat, generation, CatalogEdit::Rebase, || {
                catalog.structural_rebase_checked(
                    chat,
                    expected_release,
                    expected_revision,
                    Some(expected_reason),
                )
            })
    }

    pub fn tools_state(
        &self,
        chat: &str,
        skills: Value,
        web_search: Value,
        disabled: &Value,
    ) -> Result<Value> {
        ensure!(
            !self.0.closing.load(Ordering::Acquire),
            "tool runtime closed"
        );
        let mut catalog = if chat.is_empty() {
            Value::Null
        } else {
            self.catalog_status(chat)?
        };
        let mut reasons = HashMap::new();
        for (name, reason) in disabled
            .as_object()
            .context("disabled tools must map aliases to reasons")?
        {
            let reason = reason
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 512 && !s.contains('\0'))
                .context("invalid disabled tool reason")?;
            reasons.insert(name.as_str(), reason);
        }
        if self.0.registry.approve.is_none() && self.0.registry.review.is_none() {
            reasons
                .entry("apply_patch")
                .or_insert("approval_unavailable");
        }
        if !Self::web_search_available(&web_search) {
            reasons
                .entry("web_search")
                .or_insert("provider_unavailable");
        }
        let mut items = Vec::new();
        for desc in self.descriptors().iter().filter(|d| d["hidden"] != true) {
            let name = desc["alias"].as_str().context("unnamed tool")?;
            let reason = if catalog["rebase_required"] == true {
                Some("stale_catalog_release")
            } else {
                reasons.get(name).copied()
            };
            let mut spec = json!({"name":name,"category":desc["category_id"],"available":reason.is_none(),
                "description":desc["description"],"params":desc.get("params").cloned().unwrap_or_else(||json!({}))});
            if let Some(reason) = reason {
                spec["disabled_reason"] = reason.into();
            }
            for key in ["when", "avoid", "prefer_over", "annotations", "methods"] {
                if let Some(value) = desc.get(key) {
                    spec[key] = value.clone();
                }
            }
            items.push(spec);
        }
        if let Some(rows) = catalog
            .get_mut("catalog_index")
            .and_then(Value::as_array_mut)
        {
            rows.retain(|row| {
                !self
                    .descriptors()
                    .iter()
                    .any(|d| d["hidden"] == true && d["alias"] == row["alias"])
            });
            for row in rows.iter_mut().filter(|r| r["enabled"] == true) {
                if let Some(reason) = row["alias"].as_str().and_then(|alias| reasons.get(alias)) {
                    row["enabled"] = false.into();
                    row["disabled_reason"] = (*reason).into();
                }
            }
        }
        Ok(
            json!({"type":"tools","items":items,"web_search":web_search,"skills":skills,"catalog":catalog}),
        )
    }
}

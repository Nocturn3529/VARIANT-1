use super::super::{
    headless::{self, worker_runtime_id},
    ToolRuntime,
};
use super::fingerprint;
use crate::kernel::CatalogEdit;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, TransactionBehavior};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;

const INVALID: &str = "worker review unavailable";

impl ToolRuntime {
    pub fn automation_review(&self, key: &str) -> Result<Value> {
        self.automation_transition(key, None, || true)
    }

    pub fn confirm_automation(&self, key: &str, expected: &Value) -> Result<()> {
        self.confirm_automation_while(key, expected, || true)
    }

    pub fn confirm_automation_while(
        &self,
        key: &str,
        expected: &Value,
        valid: impl Fn() -> bool,
    ) -> Result<()> {
        self.automation_transition(key, Some(expected), valid)
            .map(|_| ())
    }

    fn automation_transition(
        &self,
        key: &str,
        expected: Option<&Value>,
        valid: impl Fn() -> bool,
    ) -> Result<Value> {
        ensure!(
            key.len() == 12
                && key
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
                && !self.0.closing.load(Ordering::Acquire),
            INVALID
        );
        let chat = worker_runtime_id("automation", key)?;
        let link = fingerprint(&json!(["automation", key]))?;
        let _review = self.0.receipts.review_gate.lock().ok().context(INVALID)?;
        let generation = self.0.manager.generation(&chat)?;
        self.0
            .manager
            .edit_idle_catalog(&chat, generation, CatalogEdit::Rebase, || {
                self.review_idle_worker(&chat, &link, generation, expected, valid)
            })
    }

    fn review_idle_worker(
        &self,
        chat: &str,
        link: &str,
        generation: u64,
        expected: Option<&Value>,
        valid: impl Fn() -> bool,
    ) -> Result<Value> {
        let legacy = self.0.manager.legacy_worker(chat, None)?.context(INVALID)?;
        ensure!(
            legacy["owner"] == "worker:automation"
                && legacy["child"].is_null()
                && legacy["environment_digest"]
                    .as_str()
                    .is_some_and(|d| d.len() == 64),
            INVALID
        );
        let current = headless::identity("automation", chat, &legacy);
        let mut db = self.0.receipts.db.lock().ok().context(INVALID)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let saved:String=tx.query_row(
                "SELECT p.identity_json FROM kernel_worker_binding b JOIN kernel_worker_profile p USING(chat_id)
                 WHERE b.chat_id=?1 AND b.source='automation' AND b.key_hash=?2 AND p.parent_chat_id=''
                 AND length(CAST(p.identity_json AS BLOB))<=65536
                 AND NOT EXISTS(SELECT 1 FROM kernel_tool_admission a WHERE chat_id=?1
                   AND NOT EXISTS(SELECT 1 FROM kernel_tool_outcome o WHERE o.id=a.id))",
                params![chat,link],|row|row.get(0))?;
        let previous: Value = variant1_kernel_supervisor::bridge::parse_payload(saved.as_bytes())?;
        let mut normalized = current.clone();
        for field in ["selected_category_id", "mount_revision"] {
            normalized["legacy"][field] = previous["legacy"][field].clone();
        }
        ensure!(normalized == previous, INVALID);
        let reply = self.0.headless.review_automation_mount(
            chat,
            &previous["legacy"],
            &legacy,
            |review, stamp| {
                let proof =
                    fingerprint(&json!([link, previous, current, generation, stamp, review]))?;
                let reply = json!({"review":review,"proof":proof});
                ensure!(
                    expected.is_none_or(|value| value == &reply)
                        && !self.0.closing.load(Ordering::Acquire)
                        && valid(),
                    INVALID
                );
                Ok((reply, expected.is_some()))
            },
        )?;
        if expected.is_some() {
            ensure!(valid() && !self.0.closing.load(Ordering::Acquire), INVALID);
            ensure!(
                tx.execute(
                    "UPDATE kernel_worker_profile SET identity_json=?1
                    WHERE chat_id=?2 AND parent_chat_id='' AND identity_json=?3",
                    params![serde_json::to_string(&current)?, chat, saved]
                )? == 1,
                INVALID
            );
        }
        tx.commit()?;
        Ok(reply)
    }
}

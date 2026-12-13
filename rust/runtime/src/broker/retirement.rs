use super::{Cancellation, Host, ToolRuntime};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Mutex};

#[derive(Default)]
struct Calls {
    counter: u64,
    by_chat: HashMap<String, HashMap<u64, Cancellation>>,
}

#[derive(Default)]
pub(super) struct Tracking(Mutex<Calls>);

pub(super) struct Pending<'a> {
    tracker: &'a Tracking,
    chat: &'a str,
    key: u64,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if let Ok(mut calls) = self.tracker.0.lock() {
            if let Some(chat) = calls.by_chat.get_mut(self.chat) {
                chat.remove(&self.key);
                if chat.is_empty() {
                    calls.by_chat.remove(self.chat);
                }
            }
        }
    }
}

impl Host {
    pub(super) fn track<'a>(&'a self, chat: &'a str, signal: &Cancellation) -> Result<Pending<'a>> {
        let mut calls = self
            .tracking
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("broker tracking unavailable"))?;
        ensure!(!self.manager.is_tombstoned(chat)?, "tool chat is retired");
        calls.counter = calls
            .counter
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("too many tool calls"))?;
        let key = calls.counter;
        calls
            .by_chat
            .entry(chat.to_owned())
            .or_default()
            .insert(key, signal.clone());
        Ok(Pending {
            tracker: &self.tracking,
            chat,
            key,
        })
    }
}

impl Tracking {
    fn stop(&self, chat: &str) -> Result<usize> {
        let calls = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("broker tracking unavailable"))?;
        let Some(owned) = calls.by_chat.get(chat) else {
            return Ok(0);
        };
        for signal in owned.values() {
            signal.cancel();
        }
        Ok(owned.len())
    }
}

impl ToolRuntime {
    pub fn tombstone_chat(&self, chat: &str) -> Result<Value> {
        let host = &self.0;
        ensure!(
            host.manager.is_tombstoned(chat)?,
            "retire the kernel before removing tool access"
        );
        let active = host.tracking.stop(chat)?;
        let execution = host.execution.delete_chat(chat)?;
        let coding = host
            .coding
            .get()
            .map(|service| service.stop_chat(chat))
            .transpose()?;
        let unsettled = host.receipts.pending_chat(chat)?;
        let pending = active > 0 || unsettled > 0 || !host.manager.tombstone_complete(chat)?;
        let (catalog, grants) = if pending {
            (0, 0)
        } else {
            (
                host.catalog.retire_chat(chat)?,
                host.artifacts.retire_scope(chat)?,
            )
        };
        Ok(
            json!({"status":if pending{"pending"}else{"tombstoned"},"pending":pending,"runtime_chat_id":chat,
            "execution_stopped":execution,"coding":coding,"active_calls":active,"unsettled_receipts":unsettled,
            "catalog_rows":catalog,"grants_revoked":grants}),
        )
    }
}

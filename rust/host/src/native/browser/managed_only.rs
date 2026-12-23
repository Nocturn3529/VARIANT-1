use super::{manual, preferences, Browser, Peer};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use variant1_runtime::browser::BrowserRuntime;

pub(super) const SCHEMA: &str = "variant1.managed-only.v1";

fn request_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit() && !c.is_ascii_uppercase()
            }
        })
}

pub(super) fn registration(msg: &Value) -> bool {
    msg["type"] == "browser:host:register-managed"
        && msg["schema"] == SCHEMA
        && msg["request_id"].as_str().is_some_and(request_id)
        && msg.as_object().is_some_and(|map| map.len() == 3)
}

pub(super) fn selection(msg: &Value, chat: &str, kind: &str) -> bool {
    msg["type"] == kind
        && msg["scope"] == "chat"
        && !chat.is_empty()
        && msg["chat_id"] == chat
        && msg["confirmed"] == true
        && msg["request_id"].as_str().is_some_and(request_id)
        && msg.as_object().is_some_and(|map| map.len() == 7)
        && msg["selection"] == json!({"mode":"managed","headed":false,"record_sessions":false})
}

pub(super) fn catalog(runtime: &BrowserRuntime) -> Value {
    let mut modes = Vec::new();
    if runtime.headless_available() {
        modes.push("managed");
    }
    json!({"modes":modes,"fields":[],"external_confirmation_required":true,"managed_only":true})
}

impl Browser {
    pub(super) fn managed_epoch(&self) -> Option<u64> {
        let host = self.inside.lock().unwrap();
        host.managed_only.then_some(host.epoch)
    }

    pub(super) fn selection_scope(&self, peer: &Peer) -> Result<Option<u64>> {
        let host = self.inside.lock().unwrap();
        if host.managed_only {
            ensure!(manual::owned(&host, peer), preferences::STALE);
            Ok(Some(host.epoch))
        } else {
            Ok(None)
        }
    }

    pub(super) fn input_owner(&self, chat: &str, run: &str, epoch: u64) -> bool {
        let active = self.runs.lock().unwrap();
        let host = self.inside.lock().unwrap();
        host.managed_only
            && host.epoch == epoch
            && active.get(chat).is_some_and(|turn| {
                turn.owner == host.owner
                    && turn.id == run
                    && !turn.ticket.is_empty()
                    && !turn.finalizing
                    && !*turn.cancel.borrow()
            })
    }
}

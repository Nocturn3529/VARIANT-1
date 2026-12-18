use super::Native;
use anyhow::Result;
use std::sync::Arc;

impl Native {
    pub(super) fn bind_peer_updates(self: &Arc<Self>) -> Result<()> {
        let weak = Arc::downgrade(self);
        self.peers.on_change(move |change| {
            let Some(native) = weak.upgrade() else {
                return;
            };
            let Ok(listeners) = native.listeners.lock() else {
                return;
            };
            for listener in listeners.values() {
                let sid = &listener.viewed;
                if listener.pinned.as_ref().is_none_or(|pinned| pinned == sid) {
                    if let Some(event) = change.for_chat(sid) {
                        let _ = listener.out.try_send(event);
                    }
                }
            }
        })
    }
}

use super::{windows, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::{Arc, Weak};
use std::time::Duration;

const STALE: &str = "Recent cells unavailable for the current chat.";

impl Native {
    pub(super) fn cell_view(&self, peer: &Peer, msg: &Value) -> Option<Weak<()>> {
        let chat = &peer.viewed;
        let request = msg["request_id"].as_str()?;
        if self.trial
            || peer.pinned.is_some()
            || peer.out.is_closed()
            || chat.is_empty()
            || msg["chat_id"] != *chat
            || self.deletions.blocked(chat)
            || !(1..=128).contains(&request.len())
            || !request.bytes().all(|b| b.is_ascii_graphic())
        {
            return None;
        }
        let sockets = self.listeners.lock().ok()?;
        let owner = sockets.get(&peer.id)?;
        windows::reads_history(&sockets, chat, &peer.id)
            .then(|| Arc::downgrade(&owner.review_scope))
    }

    async fn cell_report(&self, peer: &Peer, msg: &Value) -> Result<(Weak<()>, Value)> {
        let scope = self.cell_view(peer, msg).context(STALE)?;
        ensure!(
            msg["type"] == "kernel:recent:get" && msg.as_object().is_some_and(|v| v.len() == 3),
            "{STALE}"
        );
        let chat = peer.viewed.clone();
        let manager = self.kernels.clone();
        let report = self
            .db(move |store| {
                store.head(&chat)?;
                ensure!(!store.is_gateway(&chat)?, "{STALE}");
                manager.recent_cells(&chat)
            })
            .await?;
        Ok((scope, report))
    }

    pub(super) async fn recent_cells(&self, peer: &mut Peer, msg: &Value) -> Result<()> {
        peer.kernel_cell_review = None;
        let mut report = self.cell_report(peer, msg).await;
        if let Ok((_, data)) = &mut report {
            if let Ok(mut binding) = self
                .cell_binding(peer, &data["history_sequence"], false, None)
                .await
            {
                data["control"] = binding["control"].take();
            }
        }
        let slot = tokio::time::timeout(Duration::from_secs(5), peer.out.reserve()).await??;
        let chat = &peer.viewed;
        let mut reply = json!({"type":"kernel:recent","request_id":msg["request_id"],"chat_id":chat,"ok":false});
        let open = !self.deletions.blocked(chat);
        let listeners = self.listeners.lock().unwrap();
        if let Some((_, report)) = report.ok().filter(|(scope, _)| {
            open && scope.strong_count() > 0 && windows::reads_history(&listeners, chat, &peer.id)
        }) {
            reply["ok"] = true.into();
            reply["report"] = report;
        } else {
            reply["error"] = STALE.into();
        }
        slot.send(reply);
        Ok(())
    }
}

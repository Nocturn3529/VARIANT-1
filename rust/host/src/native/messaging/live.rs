use super::{
    super::{send, Peer},
    Messaging, Native,
};
use anyhow::Result;
use serde_json::{json, Value};
use std::sync::Arc;
use variant1_host::gateway::Connections;

impl Messaging {
    pub(in crate::native) fn active_adapter_count(&self) -> Option<usize> {
        let _registrations = self.live.try_lock().ok()?;
        self.gateway.active_adapter_count()
    }

    pub(in crate::native) fn reviewable(&self) -> bool {
        self.links.get().is_none() && self.plugin_links.get().is_none()
    }
}

impl Native {
    pub(in crate::native) async fn messaging_live(
        self: &Arc<Self>,
        peer: &mut Peer,
        msg: &Value,
    ) -> Result<()> {
        peer.pairing_review = None;
        let service = &self.messaging;
        if self.trial || peer.pinned.is_some() || !service.reviewable() || *self.stopping.borrow() {
            peer.live_review = None;
            return send(&peer.out, Connections::refused(msg)).await;
        }
        let mut connections = service.live.lock().await;
        let updates = if msg["action"] == "start"
            && msg["approved"] == true
            && service.watching.get().is_none()
        {
            Some(service.gateway.pairing_updates()?)
        } else {
            None
        };
        let reply = connections
            .handle(
                &service.gateway,
                msg,
                &mut peer.live_review,
                self.messaging_router(),
                || !*self.stopping.borrow() && !peer.out.is_closed(),
            )
            .await;
        if reply["status"] == "starting" {
            if let Some(pending) = updates {
                self.watch_pairing(pending);
                let _ = service.watching.set(());
            }
        }
        drop(connections);
        if matches!(
            reply["status"].as_str(),
            Some("starting" | "stopped" | "unconfirmed")
        ) {
            if let Some(rows) = service
                .gateway
                .handle(&json!({"type":"messaging:get"}), false)
                .await
            {
                if let Some(status) = rows.first().filter(|v| v["type"] == "messaging:gateway") {
                    self.publish_messaging(status, Some(&peer.id));
                }
            }
        }
        send(&peer.out, reply).await
    }
}

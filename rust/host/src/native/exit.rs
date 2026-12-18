use super::{request_uuid_v4, send, Native, Peer};
use anyhow::Result;
use serde_json::{json, Value};
use std::time::Duration;

const RESULT: &str = "desktop:exit:activity:result";

impl Native {
    pub(crate) fn may_drain_kernels(&self) -> bool {
        self.kernels.activity_counts() != Some((0, 0))
    }

    async fn activity_snapshot(&self, request: &str) -> Option<Value> {
        let ledger = self.ledger.clone();
        let queued_inputs = tokio::time::timeout(
            Duration::from_millis(350),
            tokio::task::spawn_blocking(move || ledger.pending_input_count()),
        )
        .await
        .ok()?
        .ok()?
        .ok()?;
        let active_chats = self
            .active
            .try_lock()
            .ok()?
            .values()
            .filter(|run| !run.ticket.is_empty())
            .count();
        let (terminals, processes) = self.tools.execution().activity_counts()?;
        let (busy, idle) = self.kernels.activity_counts()?;
        let messaging = self.messaging.active_adapter_count()?;
        let active_jobs = self
            .work
            .active_jobs()
            .checked_add(self.catalog.local.active_download_count()?)?;
        Some(json!({
            "type": RESULT, "request_id": request, "ok": true,
            "active_chats": active_chats, "queued_inputs": queued_inputs,
            "active_jobs": active_jobs,
            "terminals": terminals, "processes": processes,
            "busy_kernels": busy, "idle_kernels": idle, "messaging_active": messaging
        }))
    }

    pub(super) async fn exit_activity(&self, peer: &Peer, msg: &Value) -> Result<()> {
        let request = msg["request_id"]
            .as_str()
            .filter(|id| request_uuid_v4(id))
            .unwrap_or_default();
        let reply = if peer.pinned.is_none()
            && !request.is_empty()
            && msg["type"] == "desktop:exit:activity"
            && msg.as_object().is_some_and(|fields| fields.len() == 2)
        {
            self.activity_snapshot(request).await
        } else {
            None
        };
        send(
            &peer.out,
            reply.unwrap_or_else(|| json!({"type": RESULT, "request_id": request, "ok": false})),
        )
        .await
    }
}

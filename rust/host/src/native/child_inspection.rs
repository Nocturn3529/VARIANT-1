use super::{send, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::task::{spawn_blocking, JoinHandle};
use variant1_host::workspace::ChildChanges;

#[derive(Default)]
pub(super) struct Updates(Option<JoinHandle<()>>);

impl Updates {
    pub(super) fn cancel(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

impl Drop for Updates {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn token(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| {
        !s.is_empty() && s.len() <= 512 && s.trim() == *s && !s.chars().any(char::is_control)
    })
}

impl Native {
    async fn inspect_children(&self, peer: &Peer, msg: &Value) -> Result<(Value, ChildChanges)> {
        let chat = &peer.viewed;
        let detail = msg["type"] == "children:detail:get";
        ensure!(
            (detail || msg["type"] == "children:snapshot:get")
                && msg["session_id"] == *chat
                && token(&msg["session_id"]).is_some()
                && peer.pinned.as_ref().is_none_or(|id| id == chat)
                && token(&msg["request_id"]).is_some()
                && msg
                    .as_object()
                    .is_some_and(|obj| obj.keys().all(|key| match key.as_str() {
                        "type" | "request_id" | "session_id" | "limit" => true,
                        "chat_id" | "id" => msg[key] == *chat,
                        "child_id" => detail,
                        _ => false,
                    })),
            "invalid child request"
        );
        let child = if detail {
            token(&msg["child_id"]).context("missing child")?
        } else {
            ""
        };
        let limit = match msg.get("limit") {
            Some(value) => value.as_i64().context("invalid child limit")?.clamp(1, 500) as usize,
            None if detail => 50,
            None => 200,
        };
        ensure!(
            self.interactive_chat(chat).await && self.has_session(chat).await,
            "invalid child owner"
        );
        let work = self.work.clone();
        let tools = self.tools.clone();
        let owner = chat.clone();
        let id = child.to_owned();
        let reply =
            spawn_blocking(move || work.child_inspection(&tools, &owner, &id, limit)).await??;
        ensure!(
            !peer.out.is_closed()
                && !*self.stopping.borrow()
                && self.interactive_chat(chat).await
                && self.has_session(chat).await,
            "stale child owner"
        );
        Ok(reply)
    }

    pub(super) async fn child_inspection(
        self: &Arc<Self>,
        peer: &mut Peer,
        msg: &Value,
    ) -> Result<()> {
        let request = token(&msg["request_id"]).unwrap_or_default();
        let Ok((mut reply, mut changes)) = self.inspect_children(peer, msg).await else {
            return send(
                &peer.out,
                json!({"type":"children:rejected","session_id":peer.viewed,"request_id":request,
                "error":"Child information is unavailable for this chat."}),
            )
            .await;
        };
        let chat = peer.viewed.clone();
        reply["session_id"] = chat.clone().into();
        reply["request_id"] = request.into();
        peer.child_updates.cancel();
        send(&peer.out, reply).await?;
        let weak = Arc::downgrade(self);
        let out = peer.out.clone();
        peer.child_updates.0 = Some(tokio::spawn(async move {
            while let Ok(revision) = changes.next_revision().await {
                let Some(host) = weak.upgrade() else { break };
                if *host.stopping.borrow()
                    || !host.interactive_chat(&chat).await
                    || !host.has_session(&chat).await
                {
                    break;
                }
                let event = json!({"type":"children:changed","session_id":chat,"revision":revision,"schema":"variant1.children-changed.v1"});
                if send(&out, event).await.is_err() {
                    break;
                }
            }
        }));
        Ok(())
    }
}

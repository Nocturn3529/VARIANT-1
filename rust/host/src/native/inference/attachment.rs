use super::super::{field, secret, send, turn::Admission, windows, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::Arc;

const FAILED: &str = "local_attachment_unavailable";

fn identifier(msg: &Value, name: &str) -> bool {
    let value = field(msg, name);
    !value.is_empty()
        && value.len() <= 256
        && msg[name] == value
        && !value.chars().any(char::is_control)
}

impl Native {
    pub(in crate::native) fn detach_server_owner(&self, owner: &str) {
        self.catalog.servers.detach_owner(owner);
    }

    pub(in crate::native) fn detach_server_chat(&self, chat: &str) {
        self.catalog.servers.detach_chat(chat);
    }

    pub(in crate::native) fn detach_servers(&self) {
        self.catalog.servers.shutdown();
    }

    pub(in crate::native) fn attachment_idle(&self, chat: &str, owner: &str) -> Result<u64> {
        ensure!(
            !*self.stopping.borrow() && !self.deletions.blocked(chat) && {
                let listeners = self.listeners.lock().unwrap();
                windows::inline(&listeners, chat, owner)
                    && listeners
                        .get(owner)
                        .is_some_and(|v| v.pinned.is_none() && !v.out.is_closed())
            },
            FAILED
        );
        let queue = self.ledger.snapshot(chat)?;
        ensure!(
            queue["items"].as_array().is_some_and(Vec::is_empty)
                && self
                    .ledger
                    .reply_notice(&self.store, chat, "admission")?
                    .is_none()
                && !self.store.legacy_commit_pending(chat)?,
            FAILED
        );
        queue["revision"].as_u64().context(FAILED)
    }

    async fn attachment_action(
        self: &Arc<Self>,
        peer: &Peer,
        msg: &Value,
        action: &str,
    ) -> Result<Option<Value>> {
        let pending = self.catalog.servers.take(&peer.id);
        let chat = field(msg, "chat_id");
        let request = field(msg, "request_id");
        let get = action == "get";
        let disconnect = action == "disconnect";
        ensure!(
            peer.pinned.is_none()
                && chat == peer.viewed
                && identifier(msg, "chat_id")
                && identifier(msg, "request_id")
                && (get || disconnect || action == "connect")
                && msg["type"] == format!("inference:attachment:{action}")
                && msg
                    .as_object()
                    .is_some_and(|row| row.keys().all(|k| matches!(
                        k.as_str(),
                        "type" | "chat_id" | "request_id"
                    ) || !get
                        && matches!(k.as_str(), "confirmed" | "review")))
                && (get || msg["confirmed"] == true),
            FAILED
        );
        let _access = self.claim_window(chat, &peer.id).context(FAILED)?;
        let guard = Admission::reserve(self, chat, peer, "")?;
        let owner = peer.id.clone();
        let sid = chat.to_owned();
        let host = self.clone();
        if get {
            let request = request.to_owned();
            return self
                .db(move |store| {
                    let switch = store.begin_model_switch(&sid)?;
                    let queue = host.attachment_idle(&sid, &owner)?;
                    host.catalog
                        .review_attachment(&owner, &request, switch, queue, secret()?)
                })
                .await
                .map(Some);
        }
        let review = pending.context(FAILED)?;
        self.catalog
            .servers
            .claim(&owner, request, chat, disconnect, &msg["review"], &review)?;
        let out = peer.out.clone();
        let request = msg.clone();
        tokio::spawn(async move {
            let result = host
                .complete_attachment(guard, review.clone(), disconnect)
                .await;
            host.catalog.servers.release(&owner, &review);
            let op = if disconnect { "disconnect" } else { "connect" };
            let _ = send(&out, Self::attachment_response(&request, op, result)).await;
        });
        Ok(None)
    }

    async fn complete_attachment(
        self: &Arc<Self>,
        guard: Admission,
        review: Arc<super::super::catalog::AttachmentReview>,
        disconnect: bool,
    ) -> Result<Value> {
        let host = self.clone();
        let sid = review.chat().to_owned();
        let owner = guard.run.owner.clone();
        let before = review.clone();
        self.db(move |store| {
            ensure!(host.attachment_idle(&sid, &owner)? == before.queue, FAILED);
            host.catalog.check_attachment(&store, &owner, &before)
        })
        .await?;
        let mut stop = self.stopping.subscribe();
        let mut cancelled = guard.run.cancel.subscribe();
        let socket = if disconnect {
            None
        } else {
            Some(tokio::select! {
                biased;
                _=stop.wait_for(|v|*v)=>anyhow::bail!(FAILED),
                _=cancelled.wait_for(|v|*v)=>anyhow::bail!(FAILED),
                _=guard.out.closed()=>anyhow::bail!(FAILED),
                result=review.connect()=>result?,
            })
        };
        let sid = review.chat().to_owned();
        let owner = guard.run.owner.clone();
        let host = self.clone();
        let out = guard.out.clone();
        self.db(move |store| {
            ensure!(host.attachment_idle(&sid, &owner)? == review.queue, FAILED);
            let reply = host
                .catalog
                .finish_attachment(&store, &owner, &review, socket, || {
                    !out.is_closed() && !*cancelled.borrow() && !*stop.borrow()
                })?;
            host.usage.lock().unwrap().remove(&sid);
            Ok(reply)
        })
        .await
    }

    pub(super) async fn attachment_request(
        self: &Arc<Self>,
        peer: &Peer,
        msg: &Value,
    ) -> Result<()> {
        let operation = field(msg, "type")
            .strip_prefix("inference:attachment:")
            .unwrap_or_default();
        let reply = match self.attachment_action(peer, msg, operation).await {
            Ok(None) => return Ok(()),
            Ok(Some(value)) => Ok(value),
            Err(err) => Err(err),
        };
        send(&peer.out, Self::attachment_response(msg, operation, reply)).await
    }

    fn attachment_response(msg: &Value, operation: &str, reply: Result<Value>) -> Value {
        let mut result = match reply {
            Ok(mut data) => {
                data["ok"] = true.into();
                data
            }
            Err(_) => json!({"ok":false,"error":FAILED,"retryable":false}),
        };
        result["type"] = "inference:attachment".into();
        result["operation"] = match operation {
            "get" | "connect" | "disconnect" => operation,
            _ => "unknown",
        }
        .into();
        for name in ["request_id", "chat_id"] {
            if identifier(msg, name) {
                result[name] = msg[name].clone();
            }
        }
        result
    }
}

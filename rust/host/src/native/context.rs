use super::{field, send, ActiveRuns, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::Arc;
use variant1_host::{sessions::SessionStore, workspace::WorkService};
use variant1_runtime::{
    bridge::Cancellation,
    context::{SessionContext, Snapshot},
    kernel::KernelManager,
};

pub(super) fn reader(
    store: SessionStore,
    work: WorkService,
    active: ActiveRuns,
    kernels: KernelManager,
) -> Snapshot {
    Arc::new(move |req| {
        let chat = field(req, "chat_id");
        let child = field(req, "child_id");
        if req["surface"] == "child_kernel" {
            let parent = work.authorize_child_context(req)?;
            ensure!(
                !store.is_gateway(&parent)?
                    && req["generation"].as_u64() == Some(kernels.generation(chat)?),
                "child context owner changed"
            );
            return Ok(
                json!({"chat_id":chat,"source_chat_id":chat,"child_id":"","cursor":null,
                "items":[],"has_more":false,"next_cursor":0}),
            );
        }
        let head = store.head(chat)?;
        ensure!(!store.is_gateway(chat)?, "interactive context required");
        match field(req, "surface") {
            "kernel" => {
                let run = active
                    .lock()
                    .unwrap()
                    .get(chat)
                    .cloned()
                    .context("context owner ended")?;
                let scope = &req["scope"];
                ensure!(
                    !run.ticket.is_empty()
                        && !run.finalizing
                        && !*run.cancel.borrow()
                        && req["run_id"] == run.id
                        && req["origin"]["run_id"] == run.id
                        && scope["chat_id"] == chat
                        && scope["conversation_id"] == head.conversation_id
                        && scope["branch_id"] == head.branch_id
                        && scope["kernel_generation"] == req["generation"]
                        && req["generation"].as_u64() == Some(kernels.generation(chat)?),
                    "context owner changed"
                );
            }
            "websocket" => ensure!(
                !field(req, "request_id").is_empty(),
                "missing context request"
            ),
            _ => anyhow::bail!("unknown context caller"),
        }
        if child.is_empty() {
            return store.capture_context(chat, req);
        }
        let row =
            work.child(&json!({"action":"refresh","parent_chat_id":chat,"child_id":child}))?;
        let source = field(&row, "child_chat_id");
        ensure!(
            row["parent_chat_id"] == chat
                && row["child_id"] == child
                && source.starts_with("childchat_")
                && field(&row, "deletion_state").is_empty()
                && req.get("source_chat_id").is_none_or(|id| id == source),
            "child context unavailable"
        );
        ensure!(
            req["head"].is_null() && req["action"] != "source",
            "no child transcript"
        );
        Ok(
            json!({"chat_id":chat,"source_chat_id":source,"child_id":child,"cursor":null,
            "items":[],"has_more":false,"next_cursor":0}),
        )
    })
}

struct Pending(Cancellation);

impl Drop for Pending {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl Native {
    async fn child_roster(&self, chat: &str) -> Result<Value> {
        let rows = self
            .child_request(json!({"action":"tree","parent_chat_id":chat,"limit":100}))
            .await?;
        let items = rows["items"]
            .as_array()
            .context("child list unavailable")?
            .iter()
            .filter(|item| item["read_only"] != true)
            .filter(|item| !matches!(field(item, "deletion_state"), "deleted" | "deleting"))
            .map(|item| {
                json!({"child_id":item["child_id"],"name":item["name"],"status":item["status"],
                 "deletion_state":field(item,"deletion_state")})
            })
            .collect::<Vec<_>>();
        let mut roster = json!({"items":items,"truncated":rows["truncated"]==true});
        if rows.get("legacy_read_only").is_some() {
            roster["legacy_read_only"] = rows["legacy_read_only"].clone();
            roster["legacy_incomplete"] = rows["legacy_incomplete"].clone();
        }
        Ok(roster)
    }

    async fn context_operation(&self, peer: &Peer, msg: &Value, op: &str) -> Result<Value> {
        let chat = &peer.viewed;
        ensure!(
            msg.get("chat_id").is_none_or(|id| id == chat)
                && msg.get("session_id").is_none_or(|id| id == chat)
                && !field(msg, "request_id").is_empty()
                && self.interactive_chat(chat).await,
            "invalid context owner"
        );
        if op == "children" {
            return self.child_roster(chat).await;
        }
        if op == "export" {
            ensure!(
                peer.pinned.is_none()
                    && msg["user_initiated"] == true
                    && msg["approved_path"] == msg["path"]
                    && !field(msg, "path").is_empty()
                    && msg.get("overwrite").is_none_or(|v| v == false),
                "export requires a new file chosen in the main window"
            );
        }
        ensure!(
            matches!(
                op,
                "capture"
                    | "refresh"
                    | "views"
                    | "read"
                    | "status"
                    | "search"
                    | "expand"
                    | "export"
            ),
            "unsupported context request"
        );
        let pending = Pending(Cancellation::default());
        let cancel = pending.0.clone();
        let service: SessionContext = self.context.clone();
        let sid = chat.clone();
        let mut request = msg.clone();
        request["chat_id"] = sid.clone().into();
        tokio::task::spawn_blocking(move || service.operate(&sid, &request, &cancel)).await?
    }

    pub(super) async fn context_request(&self, peer: &Peer, msg: &Value) -> Result<()> {
        let operation = field(msg, "operation");
        let mut reply = json!({"type":"external-context:result","request_id":msg["request_id"],
            "operation":operation,"chat_id":peer.viewed,"ok":false});
        match self.context_operation(peer, msg, operation).await {
            Ok(result) => {
                reply["ok"] = true.into();
                reply["result"] = result;
            }
            Err(_) => {
                reply["error"] = json!({"code":"context_request_invalid","message":"Context unavailable in this conversation. Refresh and try again."})
            }
        }
        send(&peer.out, reply).await
    }
}

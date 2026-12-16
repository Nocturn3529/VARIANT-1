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

#[cfg(windows)]
fn pin_export_directory(request: &Value) -> Result<Vec<std::fs::File>> {
    let raw = request["path"].as_str().context("missing export path")?;
    ensure!(
        raw.chars().count() <= 32768
            && raw.as_bytes().get(1) == Some(&b':')
            && !raw.ends_with(['\\', '/'])
            && variant1_workbench_files::is_windows_project_path(raw),
        "choose a local destination"
    );
    let parent = std::path::Path::new(raw)
        .parent()
        .context("missing export directory")?;
    let (_, pins) = variant1_workbench_files::windows::pin_project(parent)?;
    Ok(pins)
}

fn export_failure(reply: &mut Value, error: &anyhow::Error) {
    let (code, message) = if variant1_runtime::broker::is_unknown_effect(error)
        || error.is::<tokio::task::JoinError>()
    {
        reply["outcome_unconfirmed"] = true.into();
        (
            "context_export_unconfirmed",
            "Export could not be confirmed. Check the destination before trying again.",
        )
    } else if SessionContext::export_conflict(error) {
        (
            "context_export_exists",
            "A file already exists there. Choose a new file.",
        )
    } else {
        ("context_export_refused", "Export was refused. Check the selected conversation, saved view and new file outside the app profile.")
    };
    reply["error"] = json!({"code":code,"message":message});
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

    async fn context_operation(
        self: &Arc<Self>,
        peer: &Peer,
        msg: &Value,
        op: &str,
    ) -> Result<Value> {
        let chat = &peer.viewed;
        ensure!(
            msg.get("chat_id").is_none_or(|id| id == chat)
                && msg.get("session_id").is_none_or(|id| id == chat)
                && !field(msg, "request_id").is_empty(),
            "invalid context owner"
        );
        let export = if op == "export" {
            ensure!(
                peer.pinned.is_none()
                    && msg["chat_id"] == chat.as_str()
                    && !field(msg, "view_id").is_empty()
                    && msg["user_initiated"] == true
                    && msg["approved_path"] == msg["path"]
                    && !field(msg, "path").is_empty()
                    && msg.get("overwrite").is_none_or(|v| v == false),
                "export requires a new file chosen in the main window"
            );
            let listeners = self.listeners.lock().unwrap();
            let socket = listeners.get(&peer.id).context("export owner ended")?;
            ensure!(
                super::windows::inline(&listeners, chat, &peer.id),
                "export requires a loaded, docked chat"
            );
            let scope = Arc::downgrade(&socket.review_scope);
            Some((self.clone(), peer.id.clone(), peer.out.clone(), scope))
        } else {
            None
        };
        ensure!(self.interactive_chat(chat).await, "invalid context owner");
        if op == "children" {
            return self.child_roster(chat).await;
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
        tokio::task::spawn_blocking(move || {
            let _claim = if let Some((host, owner, socket, scope)) = &export {
                let claim = host
                    .claim_window(&sid, owner)
                    .context("export owner changed")?;
                ensure!(
                    host.review_scope(&sid, owner)
                        .is_some_and(|current| scope.ptr_eq(&current))
                        && !socket.is_closed()
                        && !cancel.is_cancelled()
                        && !*host.stopping.borrow()
                        && !host.deletions.blocked(&sid),
                    "export owner changed"
                );
                Some(claim)
            } else {
                None
            };
            #[cfg(windows)]
            let _pins = export
                .is_some()
                .then(|| pin_export_directory(&request))
                .transpose()?;
            service.operate(&sid, &request, &cancel)
        })
        .await?
    }

    pub(super) async fn context_request(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let operation = field(msg, "operation");
        let mut reply = json!({"type":"external-context:result","request_id":msg["request_id"],
            "operation":operation,"chat_id":peer.viewed,"ok":false});
        match self.context_operation(peer, msg, operation).await {
            Ok(result) => {
                reply["ok"] = true.into();
                reply["result"] = result;
            }
            Err(error) if operation == "export" => export_failure(&mut reply, &error),
            Err(_) => {
                reply["error"] = json!({"code":"context_request_invalid","message":"Context unavailable in this conversation. Refresh and try again."})
            }
        }
        send(&peer.out, reply).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_errors_do_not_expose_paths_or_encourage_replay() {
        let mut refused = json!({"ok":false});
        export_failure(&mut refused, &anyhow::anyhow!("private-path"));
        assert_eq!(refused["error"]["code"], "context_export_refused");
        assert!(refused.get("outcome_unconfirmed").is_none());
        let mut uncertain = json!({"ok":false});
        export_failure(
            &mut uncertain,
            &variant1_runtime::broker::unknown_effect("private-path"),
        );
        assert_eq!(uncertain["error"]["code"], "context_export_unconfirmed");
        assert_eq!(uncertain["outcome_unconfirmed"], true);
        for reply in [refused, uncertain] {
            assert!(!reply.to_string().contains("private-path"));
            assert!(reply.get("result").is_none());
        }
    }
}

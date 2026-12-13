use super::{field, send, Admission, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::Arc;

impl Native {
    pub(super) async fn edit_session(&self, peer: &Peer, msg: &Value) -> Result<()> {
        let id = field(msg, "id").to_owned();
        let kind = field(msg, "type").to_owned();
        let value = msg["value"].as_bool();
        let title = field(msg, "title").to_owned();
        self.db(move |s| match kind.as_str() {
            "chat:session:rename" => s.rename(&id, &title),
            "chat:session:pin" => s.set_flag(&id, Some(value.context("pin value required")?), None),
            "chat:session:archive" => {
                s.set_flag(&id, None, Some(value.context("archive value required")?))
            }
            _ => anyhow::bail!("invalid metadata action"),
        })
        .await?;
        self.list(peer).await
    }

    pub(super) async fn annotate(&self, peer: &Peer, msg: &Value) -> Result<()> {
        let id = field(msg, "id");
        let sid = if id.is_empty() { &peer.viewed } else { id };
        let run: String = field(msg, "run_id").chars().take(512).collect();
        let key: String = field(msg, "request_id").chars().take(96).collect();
        let mut reply = json!({"type":"chat:session:annotated","id":sid,"run_id":run,"request_id":key,"ok":false});
        let steps = msg.get("steps").cloned();
        let receipt = msg.get("receipt").cloned();
        let selected = sid.to_owned();
        if !self.has_session(sid).await {
            reply["error"] = "unknown session".into();
        } else if matches!(
            self.db(move |s| s.save_last_assistant_annotation(
                &selected,
                &run,
                steps.as_ref(),
                receipt.as_ref()
            ))
            .await,
            Ok(true)
        ) {
            reply["ok"] = true.into();
        } else {
            reply["error"] = "could not annotate session".into();
        }
        send(&peer.out, reply).await
    }

    async fn bind(self: &Arc<Self>, peer: &Peer, chat: &str, msg: &Value) -> Result<Value> {
        let root = match &msg["root"] {
            Value::Null => None,
            Value::String(path) => Some(path.clone()),
            _ => anyhow::bail!("invalid_project_root"),
        };
        ensure!(self.interactive_chat(chat).await, "unknown_chat");
        let guard = Admission::reserve(self, chat, peer, "")
            .map_err(|_| anyhow::anyhow!("session_busy"))?;
        let host = self.clone();
        let chat = chat.to_owned();
        tokio::spawn(async move {
            let _guard = guard;
            let target = chat.clone();
            let proposed = root.clone();
            let changed = host
                .db(move |s| {
                    Ok(s.get_project(&target)?
                        != variant1_host::sessions::SessionStore::validate_project(
                            proposed.as_deref(),
                        )?)
                })
                .await?;
            if changed {
                host.integrations.connectors.disconnect_chat(&chat).await?;
                let status = host.kernels.status(&chat)?;
                if let Some(generation) = status["generation"].as_u64().filter(|n| *n > 0) {
                    host.kernels.retire(&chat, generation).await?;
                }
            }
            host.db(move |s| s.set_project_snapshot(&chat, root.as_deref()))
                .await
        })
        .await?
    }

    pub(super) async fn project(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let chat = field(msg, "chat_id");
        let chat = if chat.is_empty() {
            field(msg, "session_id")
        } else {
            chat
        };
        let request: String = field(msg, "request_id").chars().take(512).collect();
        let mut reply = json!({"type":"chat:project:result","chat_id":chat,"request_id":request,"ok":false,"project":null});
        match self.bind(peer, chat, msg).await {
            Ok(state) => {
                reply["ok"] = true.into();
                reply["project"] = state["project"].clone();
                reply["project_revision"] = state["project_revision"].clone();
            }
            Err(error) => {
                let error = error.to_string();
                let code = match error.as_str() {
                    "invalid_project_root"
                    | "project_root_not_absolute"
                    | "project_root_not_directory"
                    | "project_binding_corrupt"
                    | "session_busy"
                    | "unknown_chat" => &error,
                    _ => "project_update_failed",
                };
                reply["error"] = json!({"code":code,"message":code.replace('_'," ")});
                return send(&peer.out, reply).await;
            }
        }
        send(&peer.out, reply).await?;
        self.list(peer).await
    }

    pub(super) async fn inventory(&self, peer: &Peer, msg: &Value) -> Result<()> {
        let manager = self.kernels.clone();
        let pinned = peer.pinned.clone();
        let mut items = self
            .db(move |store| {
                let mut items = manager.live_inventory()?;
                if let Some(chat) = pinned {
                    items.retain(|row| row["chat_id"] == chat);
                }
                for item in &mut items {
                    let chat = field(item, "chat_id").to_owned();
                    let meta = store.get_session_metadata(&chat)?.unwrap_or_default();
                    item["title"] = meta["title"]
                        .as_str()
                        .filter(|v| !v.is_empty())
                        .unwrap_or(&chat)
                        .into();
                }
                Ok(items)
            })
            .await?;
        {
            let active = self.active.lock().unwrap();
            for item in &mut items {
                item["busy"] = (active.contains_key(field(item, "chat_id"))
                    || matches!(field(item, "state"), "busy" | "starting")
                    || self.workers.busy(field(item, "chat_id")))
                .into();
            }
        }
        let children = if peer.pinned.is_none() {
            self.child_request(json!({"action":"capacity"}))
                .await
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        send(
            &peer.out,
            json!({"type":"kernel:inventory:result","items":items,
            "request_id":msg["request_id"],"children_capacity":children}),
        )
        .await
    }

    pub(super) async fn release(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let chat = field(msg, "chat_id");
        let generation = msg["generation"].as_u64().filter(|n| *n > 0);
        let result = if chat.is_empty() || !self.has_session(chat).await {
            json!({"status":"invalid","error":"invalid_chat_scope"})
        } else if let Some(expected) = generation {
            if let Ok(_guard) = Admission::reserve(self, chat, peer, "") {
                self.kernels
                    .release_idle(chat, expected)
                    .await
                    .unwrap_or_else(|_| json!({"status":"error"}))
            } else {
                json!({"status":"busy"})
            }
        } else {
            json!({"status":"invalid","error":"generation is required"})
        };
        let error = match field(&result, "status") {
            "closed" | "absent" => "",
            "stale" => "Kernel generation changed. Refresh before closing.",
            "busy" => "Stop the active run before closing this kernel.",
            "checkpoint_failed" => "Saving the checkpoint failed. The kernel is still running.",
            "invalid" => field(&result, "error"),
            _ => "Kernel cleanup failed. Refresh to inspect its state.",
        };
        send(
            &peer.out,
            json!({"type":"kernel:release:result","request_id":msg["request_id"],"chat_id":chat,
            "ok":error.is_empty(),"error":error,"result":result}),
        )
        .await
    }

    pub(super) async fn inspect_kernel(&self, peer: &Peer, msg: &Value) -> Result<()> {
        let kind = field(msg, "type");
        let chat = if kind == "kernel:history" && !field(msg, "chat_id").is_empty() {
            field(msg, "chat_id")
        } else {
            &peer.viewed
        };
        ensure!(self.has_session(chat).await, "unknown session");
        let limit = msg["limit"].as_u64().unwrap_or(100).clamp(1, 500) as usize;
        let mut reply = if kind == "kernel:namespace" {
            self.kernels.namespace(chat, limit).await?
        } else {
            let after = msg["after_sequence"].as_u64().unwrap_or_default();
            let tail = if kind == "kernel:history" && !msg["tail"].is_null() {
                Some(
                    msg["tail"]
                        .as_u64()
                        .filter(|n| (1..=50).contains(n))
                        .context("invalid tail")? as usize,
                )
            } else {
                None
            };
            let labels = kind == "kernel:history";
            let manager = self.kernels.clone();
            let owner = chat.to_owned();
            let history = tokio::task::spawn_blocking(move || {
                manager.history(&owner, after, limit, tail, labels)
            })
            .await??;
            if labels {
                history
            } else {
                json!({"schema":"variant1.kernel-snapshot.v1","runtime_chat_id":chat,
                    "status":self.kernels.status(chat)?,"history":history["items"],"cursor":history["next_sequence"]})
            }
        };
        reply["type"] = if kind == "kernel:get" {
            "kernel:snapshot"
        } else {
            kind
        }
        .into();
        reply["request_id"] = msg["request_id"].clone();
        send(&peer.out, reply).await
    }

    pub(super) async fn kernel_command(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let supplied = field(msg, "chat_id");
        let chat = if supplied.is_empty() {
            &peer.viewed
        } else {
            supplied
        };
        let key = field(msg, "request_id");
        let op = match field(msg, "type") {
            "kernel:interrupt" => "interrupt",
            "kernel:notebook:export" => "notebook.export",
            "kernel:restart" => "restart",
            _ => anyhow::bail!("unknown kernel operation"),
        };
        let mut reply = json!({"type":"kernel:rejected","schema":"variant1.kernel-command.v1",
            "operation":op,"request_id":key,"reason_code":"ValueError","error":"invalid kernel command"});
        if !supplied.is_empty() {
            reply["chat_id"] = supplied.into()
        }
        let generation = msg["generation"].as_u64().filter(|n| *n > 0);
        if !key.is_empty()
            && (msg["generation"].is_null() || generation.is_some())
            && self.has_session(chat).await
        {
            let result = if op == "notebook.export" {
                let manager = self.kernels.clone();
                let after = msg["after_sequence"].as_u64().unwrap_or_default();
                let limit = msg["limit"].as_u64().unwrap_or(200).clamp(1, 500) as usize;
                let target = chat.to_owned();
                tokio::task::spawn_blocking(move || manager.export_notebook(&target, after, limit))
                    .await?
            } else if op == "interrupt" {
                self.kernels.interrupt(chat, generation, "stop")
            } else if let Ok(_guard) = Admission::reserve(self, chat, peer, "") {
                self.kernels.restart(chat, generation).await.map(|mut r| {
                    r["requested_reason"] = field(msg, "reason")
                        .chars()
                        .take(512)
                        .collect::<String>()
                        .into();
                    r
                })
            } else {
                Ok(json!({"status":"busy","runtime_chat_id":chat,"operation":op}))
            };
            if let Ok(result) = result {
                reply["type"] = "kernel:accepted".into();
                reply["result"] = result;
                let body = reply.as_object_mut().unwrap();
                body.remove("error");
                body.remove("reason_code");
            }
        }
        send(&peer.out, reply).await
    }
}

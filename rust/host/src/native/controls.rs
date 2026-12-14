use super::{field, send, Admission, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::Arc;

fn matches_kernel_chat(msg: &Value, chat: &str) -> bool {
    !chat.is_empty()
        && chat.trim() == chat
        && msg["chat_id"] == chat
        && msg.get("review_id").is_none()
        && msg.get("approved").is_none()
        && ["id", "session_id"]
            .iter()
            .all(|key| msg.get(key).is_none_or(|v| v == chat))
}

impl Native {
    pub(super) async fn pause_after_stop(&self, sid: &str) -> Value {
        let view = self
            .goal(json!({"action":"pause_for_stop","chat_id":sid}))
            .await
            .unwrap_or_else(
                |_| json!({"status":"failed","error":"Could not save the paused goal."}),
            );
        if view["status"] == "paused" {
            if let Ok(goal) = self.goal(json!({"action":"current","chat_id":sid})).await {
                self.notify(
                    sid,
                    json!({"type":"goal:updated","session_id":sid,"goal":goal}),
                    None,
                );
            }
        }
        self.speech.cancel(sid).await;
        view
    }

    pub(super) async fn runtime_action(
        self: &Arc<Self>,
        peer: &mut Peer,
        msg: &Value,
    ) -> Result<()> {
        let chat = match msg.get("id") {
            None => peer.viewed.clone(),
            Some(id) => id.as_str().unwrap_or_default().to_owned(),
        };
        let action = field(msg, "action");
        let reject = |error: &str| json!({"type":"chat:session:error","id":chat,"request_id":msg["request_id"],"error":error});
        if chat.trim().is_empty()
            || chat.trim() != chat
            || ["chat_id", "session_id"]
                .iter()
                .any(|k| msg.get(k).is_some_and(|v| v != &chat))
            || self.deletions.blocked(&chat)
        {
            return send(&peer.out, reject("Invalid chat for this action.")).await;
        }
        let outcome = match action {
            "stop_cell" => {
                let Some(_control) = self.claim_window(&chat, &peer.id) else {
                    return send(
                        &peer.out,
                        reject("This window no longer controls the chat."),
                    )
                    .await;
                };
                let run = self.active.lock().unwrap().get(&chat).cloned();
                let target = run
                    .as_ref()
                    .filter(|r| r.owner != "gateway" && !r.ticket.is_empty() && !r.finalizing);
                let pinned = msg.get("run_id").is_some() || msg.get("admission_id").is_some();
                if pinned
                    && target
                        .is_none_or(|r| r.id != msg["run_id"] || r.admission != msg["admission_id"])
                {
                    return send(&peer.out, reject("The active turn has changed.")).await;
                }
                if let Some(r) = target {
                    r.cancel.send_replace(true);
                } else if run.is_some()
                    || !self.interactive_chat(&chat).await
                    || !self.has_session(&chat).await
                {
                    return send(&peer.out, reject("This chat cannot be stopped.")).await;
                }
                let pause = self.pause_after_stop(&chat).await;
                json!({"cancel_requested":target.is_some(),"goal_pause":pause})
            }
            "restart_kernel" | "stop_kernel" => {
                let Ok(_guard) = Admission::reserve(self, &chat, peer, "") else {
                    return send(
                        &peer.out,
                        reject("Stop the active turn before closing the kernel."),
                    )
                    .await;
                };
                if !self.interactive_chat(&chat).await || !self.has_session(&chat).await {
                    return send(&peer.out, reject("Session unavailable.")).await;
                }
                let state = if let Some(generation) = msg["generation"].as_u64().filter(|n| *n > 0)
                {
                    if generation != self.kernels.generation(&chat)? {
                        return send(&peer.out, reject("The kernel generation has changed.")).await;
                    }
                    if action == "restart_kernel" {
                        self.kernels.restart(&chat, Some(generation)).await?
                    } else {
                        self.kernels.release_idle(&chat, generation).await?
                    }
                } else if msg.get("generation").is_none()
                    && self.kernels.live_status(&chat)?["state"] == "absent"
                {
                    json!({"status":"absent"})
                } else {
                    return send(
                        &peer.out,
                        reject("Refresh the kernel inventory and try again."),
                    )
                    .await;
                };
                if !matches!(field(&state, "status"), "closed" | "absent") {
                    return send(
                        &peer.out,
                        reject("Kernel could not be closed. Check its status before retrying."),
                    )
                    .await;
                }
                json!({"kernel_closed":state["status"]=="closed"})
            }
            "reset_session_tools" => {
                return send(
                    &peer.out,
                    reject("Open the current chat’s tool catalog and confirm Reset there."),
                )
                .await
            }
            _ => return send(&peer.out, reject("Unknown runtime action.")).await,
        };
        send(
            &peer.out,
            json!({"type":"chat:runtime:action:done","id":chat,"request_id":msg["request_id"],
            "action":action,"goal_pause":outcome["goal_pause"],"outcome":outcome}),
        )
        .await?;
        if chat == peer.viewed {
            self.session(peer, &chat, None).await?;
        }
        Ok(())
    }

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
                host.revoke_desktop(&chat).await?;
                host.browser.external.release(&chat).await?;
                host.integrations.grants.revoke(&chat, None);
                host.integrations.connectors.disconnect_chat(&chat).await?;
                let status = host.kernels.live_status(&chat)?;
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
        let result = if !matches_kernel_chat(msg, chat) || !self.has_session(chat).await {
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
        let valid = if op == "notebook.export" {
            msg["generation"].is_null() || generation.is_some()
        } else {
            matches_kernel_chat(msg, supplied)
                && generation.is_some()
                && (op != "interrupt"
                    || (!field(msg, "execution_id").is_empty()
                        && msg["execution_id"] == field(msg, "execution_id")))
                && self.interactive_chat(chat).await
        };
        if !key.is_empty() && valid && self.has_session(chat).await {
            let result = if op == "notebook.export" {
                let manager = self.kernels.clone();
                let after = msg["after_sequence"].as_u64().unwrap_or_default();
                let limit = msg["limit"].as_u64().unwrap_or(200).clamp(1, 500) as usize;
                let target = chat.to_owned();
                tokio::task::spawn_blocking(move || manager.export_notebook(&target, after, limit))
                    .await?
            } else if op == "interrupt" {
                if let (Some(_control), Some(generation)) =
                    (self.claim_window(chat, &peer.id), generation)
                {
                    self.kernels
                        .interrupt_execution(chat, generation, field(msg, "execution_id"))
                } else {
                    Err(anyhow::anyhow!("current kernel owner required"))
                }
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

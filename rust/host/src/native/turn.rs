pub(super) mod goals;
pub(super) mod input;

use super::driver::Driver;
use super::receipts::Totals;
use super::{field, secret, send, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::{mpsc, watch};
use variant1_host::sessions::SessionHead;

#[derive(Clone)]
pub(super) struct Run {
    binding: goals::Binding,
    pub pause: variant1_host::sessions::interactive::Pause,
    inputs: Arc<tokio::sync::Mutex<()>>,
    pub images: super::browser::Images,
    pub id: String,
    pub admission: String,
    pub ticket: String,
    pub model_route: Value,
    pub owner: String,
    pub out: mpsc::Sender<Value>,
    pub finalizing: bool,
    pub cancel: watch::Sender<bool>,
}

pub(super) struct Admission {
    speech: Option<super::speech::Reply>,
    goal_launch: Value,
    cursor: Mutex<Option<(SessionHead, String)>>,
    native: Arc<Native>,
    sid: String,
    pub(super) run: Run,
    pub(super) out: mpsc::Sender<Value>,
}

struct Prompt {
    text: String,
    attachments: Value,
    references: Value,
}

struct Start {
    head: SessionHead,
    route: Value,
    pin: super::catalog::RoutePin,
    history: Vec<Value>,
    display: String,
}

impl Admission {
    pub fn reserve(native: &Arc<Native>, sid: &str, peer: &Peer, ticket: &str) -> Result<Self> {
        Self::reserve_for(native, sid, &peer.id, &peer.out, ticket)
    }

    pub(super) fn reserve_for(
        native: &Arc<Native>,
        sid: &str,
        owner: &str,
        out: &mpsc::Sender<Value>,
        ticket: &str,
    ) -> Result<Self> {
        ensure!(!sid.is_empty(), "session required");
        let run = Run {
            binding: Default::default(),
            pause: Default::default(),
            inputs: Default::default(),
            images: Default::default(),
            id: secret()?,
            finalizing: false,
            admission: secret()?,
            owner: owner.to_owned(),
            out: out.clone(),
            ticket: ticket.into(),
            model_route: Value::Null,
            cancel: watch::channel(false).0,
        };
        let mut active = native.active.lock().unwrap();
        ensure!(
            !*native.stopping.borrow()
                && !active.contains_key(sid)
                && !native.deletions.blocked(sid),
            "session busy"
        );
        active.insert(sid.to_owned(), run.clone());
        if !ticket.is_empty() {
            native.speech.supersede(sid);
        }
        Ok(Self {
            speech: None,
            goal_launch: Value::Null,
            cursor: Mutex::default(),
            native: native.clone(),
            sid: sid.into(),
            run,
            out: out.clone(),
        })
    }

    pub(super) fn event(&self, kind: &str) -> Value {
        json!({"type":kind,"session_id":self.sid,"run_id":self.run.id,"admission_id":self.run.admission,"ticket_id":self.run.ticket})
    }

    pub(super) fn images(&self) -> &super::browser::Images {
        &self.run.images
    }

    async fn begin(&self, input: Prompt) -> Result<Start> {
        let sid = self.sid.clone();
        let launch = self.goal_launch.clone();
        let ticket = self.run.ticket.clone();
        let run = self.run.clone();
        let tabs = if input
            .references
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
        {
            let chat = sid.clone();
            let key = ticket.clone();
            self.native
                .db(move |s| {
                    s.head(&chat)?;
                    ensure!(!s.has_ticket(&chat, &key)?, "duplicate ticket");
                    Ok(())
                })
                .await?;
            let mut cancel = run.cancel.subscribe();
            tokio::select! {
                tabs = self.native.browser.tabs_for_input(&sid, &run.id) => tabs,
                _ = cancel.wait_for(|v| *v) => anyhow::bail!("request cancelled"),
            }
        } else {
            Value::Null
        };
        let native = self.native.clone();
        self.native
            .db(move |s| {
                let head = s.head(&sid)?;
                ensure!(!s.has_ticket(&sid, &ticket)?, "duplicate ticket");
                let route = s
                    .model_route(&sid)?
                    .context("explicit model selection required")?;
                let pin = native.catalog.pin(Some((&s, &sid)), &route)?;
                let projection_route = pin.projection_route();
                let mut projection = s.provider_projection(&head, &projection_route)?;
                let Value::Array(mut history) = projection["messages"].take() else {
                    anyhow::bail!("invalid session projection");
                };
                ensure!(!*run.cancel.borrow(), "request cancelled");
                let mut prepared = s
                    .prepare_chat_input(&head, &input.text, &input.attachments)
                    .context("attachment_preparation_failed")?;
                prepared
                    .add_tab_references(&sid, &input.references, &tabs)
                    .context("attachment_preparation_failed")?;
                ensure!(
                    !prepared.display_text.is_empty(),
                    "attachment_preparation_failed"
                );
                ensure!(!*run.cancel.borrow(), "request cancelled");
                let mut user = json!({"role":"user","text":prepared.display_text,
                    "ticket_id":ticket,"transcript_id":format!("turn:{}",run.id)});
                if !prepared.attachments.is_empty() {
                    user["attachments"] = Value::Array(prepared.attachments);
                }
                let mut system = native
                    .chat_instructions(&s, &sid, &input.text, &mut prepared.content)
                    .map_err(|error| {
                        if let Ok(view) = native.tools.catalog_status(&sid) {
                            if view["rebase_required"] == true && view["exists"] == true {
                                match view["rebase_hint"]["reason"].as_str() {
                                    Some("stale_catalog_release") => {
                                        return anyhow::anyhow!("catalog_update_required")
                                    }
                                    Some("legacy_catalog_changed" | "stale_mutation_overlay") => {
                                        return anyhow::anyhow!("catalog_repair_required")
                                    }
                                    _ => (),
                                }
                            }
                        }
                        error
                    })?;
                run.bind(&native.work, &sid, &launch, &mut user, &mut system)?;
                history.insert(0, system);
                let mut prompt = json!({"role":"user"});
                prompt["content"] = prepared.content;
                history.push(prompt);
                let head = s.append(&head, &[user])?;
                native
                    .ledger
                    .committed(&sid, &ticket, &run.id, &run.admission)?;
                Ok(Start {
                    head,
                    route,
                    pin,
                    history,
                    display: prepared.display_text,
                })
            })
            .await
    }

    async fn run(mut self, input: Prompt) {
        let Start {
            head,
            route,
            pin,
            mut history,
            display,
        } = match self.begin(input).await {
            Ok(start) => start,
            Err(err) => {
                self.goal_failed().await;
                let sid = self.sid.clone();
                let run = self.run.clone();
                let _ = self
                    .native
                    .record(move |ledger| {
                        ledger
                            .reject(&sid, &run.ticket, &run.id, &run.admission, "launch_failed")
                            .or_else(|_| ledger.interrupt(&sid, &run.id, &run.admission))
                    })
                    .await;
                let mut rejected = self.event("chat:rejected");
                let code = err.to_string();
                let message = match code.as_str() {
                    "attachment_preparation_failed" => Some("Could not prepare this message. Check the attachments and tab references."),
                    "catalog_update_required" => Some("This chat uses an older tool catalog. Open Context → Tools and review Update catalog before sending again."),
                    "catalog_repair_required" => Some("This chat’s saved tools need review. Open Context → Tools and review Repair catalog before sending again."),
                    _ => None,
                };
                if let Some(text) = message {
                    rejected["error"] = code.into();
                    rejected["text"] = text.into();
                } else {
                    rejected["error"] =
                        "Chat, model or ticket unavailable. Refresh the chat before retrying."
                            .into();
                }
                let _ = send(&self.out, rejected).await;
                return;
            }
        };
        *self.cursor.lock().unwrap() = Some((head, self.run.ticket.clone()));
        let user_index = history.len() - 2;
        {
            let mut runs = self.native.active.lock().unwrap();
            let Some(active) = runs.get_mut(&self.sid).filter(|run| run.id == self.run.id) else {
                return;
            };
            active.model_route = route.clone();
        }
        if send(&self.out, self.event("start")).await.is_err() {
            self.run.cancel.send_replace(true);
        }
        let mut steps = Vec::new();
        let start = Instant::now();
        let mut totals = Totals::default();
        let result = Driver::interactive(
            &self.native,
            &self.sid,
            &self.run.id,
            &self.run.cancel,
            &self,
        )
        .generate(&pin, &route, &mut history, &mut steps, &mut totals)
        .await;
        self.native
            .browser
            .external
            .finish(&self.sid, &self.run.id)
            .await;
        let cancelled = {
            let mut active = self.native.active.lock().unwrap();
            if let Some(run) = active.get_mut(&self.sid) {
                run.finalizing = true
            }
            *self.run.cancel.borrow()
        };
        let (text, status) = if cancelled {
            ("Task stopped.".to_owned(), "cancelled")
        } else if steps
            .last()
            .is_some_and(|step| step["status"] == "unknown_effect")
        {
            ("The Python worker stopped before confirming the result. Check for changes before trying again.".to_owned(),"error")
        } else {
            match result {
                Ok(answer) => (answer, "ok"),
                Err(error) => (
                    error
                        .downcast_ref::<variant1_host::models::BudgetExceeded>()
                        .map(ToString::to_string)
                        .or_else(|| {
                            error
                                .downcast_ref::<variant1_host::models::ResponseError>()
                                .filter(|e| {
                                    **e == variant1_host::models::ResponseError::SecretEgress
                                })
                                .map(ToString::to_string)
                        })
                        .or_else(|| {
                            error
                                .downcast_ref::<super::recovery::CoolingDown>()
                                .map(ToString::to_string)
                        })
                        .or_else(|| {
                            error
                                .downcast_ref::<super::driver::Outcome>()
                                .map(ToString::to_string)
                        })
                        .unwrap_or_else(|| "The model request did not complete.".to_owned()),
                    "error",
                ),
            }
        };
        let receipt = totals.receipt(&self.run.id, status, &route, start, &steps);
        let assistant = json!({"role":"assistant","text":text,"run_id":self.run.id,"steps":steps,
            "provider_summaries":totals.provider_summaries,"receipt":receipt});
        let Some((head, ticket)) = self.cursor.lock().unwrap().take() else {
            return;
        };
        let saved_receipt = receipt.clone();
        let complete = status == "ok"
            || (status == "cancelled"
                && !steps.is_empty()
                && history.last().is_some_and(|item| item["role"] == "tool"));
        let snapshot_route = (complete
            && self.native.catalog.pinned(&pin, &route, &self.sid).is_ok())
        .then(|| pin.projection_route());
        let durable = self
            .native
            .db(move |s| {
                let head =
                    s.complete_reply_with_receipt(&head, &ticket, &assistant, &saved_receipt)?;
                if let Some(route) = snapshot_route {
                    let mut safe = variant1_host::models::without_attachments(&history[1..]);
                    if let Some(row) = safe.get_mut(user_index).filter(|row| row["role"] == "user")
                    {
                        row["content"] = Value::String(display);
                    } else {
                        return Ok(());
                    }
                    if s.checkpoint_turn(&head, &route, &safe).is_err() {
                        eprintln!("[op] level=warn source=run event=checkpoint_unavailable");
                    }
                }
                Ok(())
            })
            .await
            .is_ok();
        let sid = self.sid.clone();
        let run = self.run.clone();
        let proof = receipt.clone();
        let reply = text.clone();
        let settled_ok = self
            .native
            .record(move |ledger| {
                if durable
                    && ledger
                        .settle(&sid, &run.id, &run.admission, &proof, &reply)
                        .is_ok()
                {
                    return Ok(true);
                }
                ledger.interrupt(&sid, &run.id, &run.admission)?;
                Ok(false)
            })
            .await
            .unwrap_or(false);
        let durable = durable && settled_ok;
        let goal = self
            .finish_goal(&receipt, durable, text.trim().is_empty())
            .await
            .unwrap_or_default();
        let mut done = self.event("done");
        if goal["completed_run_id"] == self.run.id {
            if let Ok(event) = self
                .native
                .goal(json!({"action":"completion_event","run_id":self.run.id,"chat_id":self.sid}))
                .await
            {
                done["goal_event"] = event;
            }
        }
        let speech = self
            .speech
            .take()
            .filter(|_| durable && status == "ok" && !cancelled)
            .map(|output| output.send(text.as_str().into()));
        done["text"] = text.into();
        done["status"] = status.into();
        done["durable"] = durable.into();
        done["cancelled"] = cancelled.into();
        done["receipt"] = receipt;
        let mut settled = self.event("run:settled");
        settled["status"] = status.into();
        settled["durable"] = durable.into();
        eprintln!("[op] level=info source=run event=task:done status={status}");
        let delivered = send(&self.out, done).await.is_ok();
        let out = self.out.clone();
        let continuation =
            (durable && status == "ok" && goal["status"] == "active" && !*self.run.cancel.borrow())
                .then(|| {
                    (
                        self.native.clone(),
                        self.sid.clone(),
                        self.run.owner.clone(),
                    )
                });
        drop(self);
        eprintln!("[op] level=info source=run event=run:settled status={status}");
        if send(&out, settled).await.is_ok() {
            if let Some((native, sid, owner)) = continuation {
                native.schedule_goal(&sid, &owner, &out, field(&goal, "goal_id"));
            } else if let Some(output) = speech.filter(|_| delivered) {
                tokio::spawn(output);
            }
        }
    }
}

impl Drop for Admission {
    fn drop(&mut self) {
        self.native.active.lock().unwrap().remove(&self.sid);
        self.native.finish_desktop(&self.sid, &self.run.id);
        self.native.browser.finish(&self.sid, &self.run.id);
        self.native.drained.notify_waiters();
    }
}

impl Native {
    pub(super) async fn submit(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let sid = field(msg, "session_id");
        let ticket = field(msg, "ticket_id");
        let text = field(msg, "text");
        let rejection = |error: &str| {
            json!({"type":"chat:rejected","session_id":sid,
            "client_id":msg["client_id"],"ticket_id":ticket,"request_id":msg["request_id"],"error":error})
        };
        let bound = |key: &str| msg.get(key).is_some_and(|v| !v.is_null() && v != "");
        let explicit = bound("admission_id") || bound("run_id") || bound("delivery");
        if msg
            .get("resume")
            .is_some_and(|v| !v.is_null() && v != false)
        {
            return send(&peer.out, rejection("resume_unavailable")).await;
        }
        if sid.is_empty()
            || (!msg["text"].is_null() && !msg["text"].is_string())
            || (text.is_empty()
                && !["attachments", "references"]
                    .iter()
                    .any(|key| msg[*key].as_array().is_some_and(|v| !v.is_empty())))
            || text.len() > 8 * 1024 * 1024
            || ticket.is_empty()
            || ticket.chars().count() > 96
        {
            return send(&peer.out, rejection("Invalid or unsupported chat input.")).await;
        }
        if !self.interactive_chat(sid).await {
            return send(
                &peer.out,
                rejection("Chat unavailable for interactive turns."),
            )
            .await;
        }
        if self.submit_active(peer, sid, msg, explicit).await? {
            return Ok(());
        }
        let Ok(mut guard) = Admission::reserve(self, sid, peer, ticket) else {
            return send(&peer.out, rejection("Chat is busy.")).await;
        };
        if sid == peer.viewed && !explicit {
            guard.speech =
                self.speech
                    .reply(&peer.speech, sid, &guard.run.id, &guard.run.admission);
        }
        tokio::spawn(guard.start_ticket(msg.clone(), peer.origin.clone())).await?;
        Ok(())
    }
}

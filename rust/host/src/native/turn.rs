mod commands;
pub(super) mod goals;
mod recovery;
mod settlement;
use commands::Command;
pub(super) mod input;

use super::driver::Driver;
use super::receipts::Totals;
use super::{field, secret, send, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::{mpsc, watch};
use variant1_host::sessions::{ChatInput, SessionHead};
use variant1_runtime::kernel::capsules::CheckpointMismatch;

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
    direct_main: bool,
    client_id: String,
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
    operation: Operation,
    history: Vec<Value>,
    display: String,
}

enum Operation {
    Model(Box<super::catalog::RoutePin>),
    Command(Command),
}

fn draft_references(rows: &Value) -> bool {
    rows.as_array().is_some_and(|rows| {
        rows.iter()
            .any(|row| matches!(row["kind"].as_str(), Some("peer_mention" | "embedded_tab")))
    })
}

fn catalog_blocker(view: &Value) -> Option<&'static str> {
    if view["rebase_required"] != true || view["exists"] != true {
        return None;
    }
    match view["rebase_hint"]["reason"].as_str() {
        Some("legacy_catalog_changed" | "stale_mutation_overlay") => {
            Some("catalog_repair_required")
        }
        _ => Some("catalog_update_required"),
    }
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
                && native.admits(sid, owner)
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
            direct_main: false,
            client_id: String::new(),
            cursor: Mutex::default(),
            native: native.clone(),
            sid: sid.into(),
            run,
            out: out.clone(),
        })
    }

    pub(super) fn event(&self, kind: &str) -> Value {
        let source = self.goal_launch["source"].as_str().unwrap_or("chat");
        json!({"type":kind,"session_id":self.sid,"run_id":self.run.id,"admission_id":self.run.admission,"ticket_id":self.run.ticket,"source":source,"client_id":self.client_id})
    }

    pub(super) fn images(&self) -> &super::browser::Images {
        &self.run.images
    }

    async fn begin(&self, mut input: Prompt) -> Result<Start> {
        let sid = self.sid.clone();
        let launch = self.goal_launch.clone();
        let direct_main = self.direct_main;
        let ticket = self.run.ticket.clone();
        let run = self.run.clone();
        let direct = if launch.is_null() {
            Command::parse(&input.text)
                .map(|command| Ok::<_, anyhow::Error>((command, command.display(&input)?)))
                .transpose()?
        } else {
            None
        };
        let mentions = draft_references(&input.references);
        let mut peers = Vec::new();
        if mentions {
            let rows = input
                .references
                .as_array_mut()
                .context("draft_mention_changed")?;
            ensure!(
                rows.len() <= 8
                    && rows.iter().all(|row| matches!(
                        row["kind"].as_str(),
                        Some("peer_mention" | "embedded_tab")
                    )),
                "draft_mention_changed"
            );
            rows.retain(|row| {
                if row["kind"] == "peer_mention" {
                    peers.push(row.clone());
                    false
                } else {
                    true
                }
            });
        }
        let (tabs, tab_workspace, tab_binding) = if input
            .references
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
        {
            let chat = sid.clone();
            let key = ticket.clone();
            let native = self.native.clone();
            let owner = run.owner.clone();
            let (workspace, binding) = self
                .native
                .db(move |s| {
                    ensure!(!s.has_ticket(&chat, &key)?, "duplicate ticket");
                    recovery::guard(&native, &s, &chat)?;
                    let binding = if mentions {
                        ensure!(
                            direct_main && native.mention_view(&chat, &owner),
                            "draft_mention_changed"
                        );
                        Some(
                            native
                                .browser
                                .mention_binding(&chat, &owner)
                                .context("draft_mention_changed")?,
                        )
                    } else {
                        None
                    };
                    Ok((
                        super::execution::workspace(&s, &chat, &native.home)?,
                        binding,
                    ))
                })
                .await?;
            let mut cancel = run.cancel.subscribe();
            let tabs = tokio::select! {
                biased;
                _ = cancel.wait_for(|v| *v) => anyhow::bail!("request cancelled"),
                tabs = async {
                    match &binding {
                        Some((epoch,_)) => self.native.browser.embedded_input_tabs(&sid,&run.id,*epoch).await,
                        None => self.native.browser.tabs_for_input(&sid, &run.id, &workspace.1["work_scope"]).await,
                    }
                } => tabs,
            };
            (tabs, Some(workspace), binding)
        } else {
            (Value::Null, None, None)
        };
        let native = self.native.clone();
        self.native
            .db(move |s| {
                let head = s.head(&sid)?;
                ensure!(!s.has_ticket(&sid, &ticket)?, "duplicate ticket");
                recovery::guard(&native, &s, &sid)?;
                if let Some(expected) = tab_workspace {
                    ensure!(
                        super::execution::workspace(&s, &sid, &native.home)? == expected,
                        "attachment_preparation_failed"
                    );
                }
                if !peers.is_empty() {
                    ensure!(
                        direct_main && native.mention_view(&sid, &run.owner),
                        "draft_mention_changed"
                    );
                    let labels = native
                        .peers
                        .draft_mentions(&sid, &peers)
                        .context("draft_mention_changed")?;
                    if !input.text.is_empty() {
                        input.text.push_str("\n\n");
                    }
                    input.text.push_str(&labels);
                }
                if let Some((command, display)) = direct {
                    s.get(&sid)
                        .context("history_unavailable")?
                        .context("history_unavailable")?;
                    ensure!(!*run.cancel.borrow(), "request cancelled");
                    let user = json!({"role":"user","text":display,"ticket_id":ticket,
                        "transcript_id":format!("turn:{}",run.id)});
                    let head = native.ledger.append_input(
                        &s,
                        &head,
                        &[user],
                        &run.id,
                        &run.admission,
                        0,
                    )?;
                    return Ok(Start {
                        head,
                        route: Value::Null,
                        operation: Operation::Command(command),
                        history: Vec::new(),
                        display: display.into(),
                    });
                }
                let route = s.model_route(&sid)?.context("model_selection_required")?;
                let pin = native.catalog.pin_for_turn(
                    &s,
                    &sid,
                    &route,
                    direct_main.then_some(run.owner.as_str()),
                )?;
                let projection_route = pin.projection_route();
                let mut projection = s
                    .provider_projection(&head, &projection_route)
                    .context("history_unavailable")?;
                let Value::Array(mut history) = projection["messages"].take() else {
                    anyhow::bail!("invalid session projection");
                };
                ensure!(!*run.cancel.borrow(), "request cancelled");
                let mut prepared = s
                    .prepare_chat_input(&head, &input.text, &input.attachments)
                    .context("attachment_preparation_failed")?;
                prepared
                    .add_tab_references(&sid, &input.references, &tabs)
                    .context(if mentions {
                        "draft_mention_changed"
                    } else {
                        "attachment_preparation_failed"
                    })?;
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
                        if let Some(reason) = native
                            .tools
                            .catalog_status(&sid)
                            .ok()
                            .as_ref()
                            .and_then(catalog_blocker)
                        {
                            return anyhow::anyhow!(reason);
                        }
                        error
                    })?;
                run.bind(&native.work, &sid, &launch, &mut user, &mut system)?;
                history.insert(0, system);
                let mut prompt = json!({"role":"user"});
                prompt["content"] = prepared.content;
                history.push(prompt);
                if let Some(expected) = tab_binding {
                    ensure!(
                        native
                            .browser
                            .mention_binding(&sid, &run.owner)
                            .context("draft_mention_changed")?
                            == expected,
                        "draft_mention_changed"
                    );
                }
                if mentions {
                    ensure!(
                        !*run.cancel.borrow() && native.mention_view(&sid, &run.owner),
                        "draft_mention_changed"
                    );
                }
                let head = native.ledger.append_input(
                    &s,
                    &head,
                    &[user],
                    &run.id,
                    &run.admission,
                    history.len() - 2,
                )?;
                Ok(Start {
                    head,
                    route,
                    operation: Operation::Model(Box::new(pin)),
                    history,
                    display: prepared.display_text,
                })
            })
            .await
    }

    async fn run(mut self, input: Prompt) {
        self.native
            .browser
            .trace_admitted(&self.sid, &self.run, self.direct_main);
        let Start {
            head,
            route,
            operation,
            mut history,
            display,
        } = match self.begin(input).await {
            Ok(start) => start,
            Err(err) => {
                self.goal_failed().await;
                let sid = self.sid.clone();
                let run = self.run.clone();
                let saved = err.to_string() == "ticket_receipt_unconfirmed";
                let _ = self
                    .native
                    .record(move |ledger| {
                        if saved {
                            return ledger.interrupt(&sid, &run.id, &run.admission);
                        }
                        ledger
                            .reject(&sid, &run.ticket, &run.id, &run.admission, "launch_failed")
                            .or_else(|_| ledger.interrupt(&sid, &run.id, &run.admission))
                    })
                    .await;
                let mut rejected = self.event("chat:rejected");
                let code = err.to_string();
                let message = match code.as_str() {
                    "ticket_receipt_unconfirmed" => Some("Your message was saved, but its input receipt was not confirmed. No action started. Reopen the chat to check the message."),
                    "history_unavailable" => Some("The saved chat could not be read. Check the profile before sending another message."),
                    "transcript_commit_required" => Some("Finish saving the interrupted reply before sending another message."),
                    "legacy_transcript_commit_required" => Some("Choose Review reply and Finish saving if available. Otherwise keep both profiles and compare the stopped copies before retrying. The previous app opens its usual profile."),
                    "command_has_attachments" => Some("Send the command without attachments or browser tabs."),
                    "local_attachment_required" => Some("Review the local server in Settings → Models → Existing server before sending from this window."),
                    "model_selection_required" => Some("Choose an available model for this chat before sending a message."),
                    "project_rebind_required" => Some("Choose a local folder in Manage chat before sending a message."),
                    "draft_mention_changed" => Some("Check the chat and choose the mentioned peer or tab again before sending."),
                    "project_root_unavailable" => Some("The saved project folder is unavailable. Restore it or choose a folder in Manage chat before sending again."),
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
        let first = head.head_node_id.clone();
        *self.cursor.lock().unwrap() = Some((head, self.run.ticket.clone()));
        let user_index = history.len().saturating_sub(2);
        let direct = matches!(&operation, Operation::Command(_));
        if direct {
            self.speech = None;
        }
        {
            let mut runs = self.native.active.lock().unwrap();
            let Some(active) = runs.get_mut(&self.sid).filter(|run| run.id == self.run.id) else {
                return;
            };
            if matches!(&operation, Operation::Model(pin) if pin.connection().is_none()) {
                active.model_route = route.clone();
            }
        }
        if send(&self.out, self.event("start")).await.is_err() {
            self.run.cancel.send_replace(true);
        }
        let mut steps = Vec::new();
        let start = Instant::now();
        let mut totals = Totals::default();
        let result = match &operation {
            Operation::Command(command) => {
                if self.boundary().await.is_ok() {
                    Ok(command.reply(&self.native).await)
                } else {
                    Err(anyhow::anyhow!("command cancelled"))
                }
            }
            Operation::Model(pin) => {
                Driver::interactive(
                    &self.native,
                    &self.sid,
                    &self.run.id,
                    &self.run.cancel,
                    &self,
                )
                .generate(pin, &route, &mut history, &mut steps, &mut totals)
                .await
            }
        };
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
        let input_lost = result
            .as_ref()
            .is_err_and(|e| e.to_string() == "ticket_receipt_unconfirmed");
        let recording_error = steps
            .last()
            .and_then(|step| step["recording_error"].as_str());
        let warning = if input_lost {
            Some("The new message was saved, but its ticket receipt was not confirmed. Check the chat before sending another message.")
        } else {
            match recording_error {
                Some("cell_settlement_unconfirmed") => Some("The Python worker replied, but the cell history could not be confirmed. Check for changes before running the cell again."),
                Some(_) => Some("The tool receipt could not be saved. Check the cell history and any changes before trying again."),
                None => None,
            }
        };
        let (text, status) = if let Some(detail) = warning {
            (
                detail.to_owned(),
                if cancelled { "cancelled" } else { "error" },
            )
        } else if cancelled {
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
                                .downcast_ref::<super::driver::PlanNotice>()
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
                        .or_else(|| {
                            error.downcast_ref::<variant1_runtime::kernel::capsules::LegacyRestoreBlocked>()
                                .map(|_| "This Python cell did not run. The saved checkpoint needs review. Open Context → Python to check recovery options or turn off automatic restore to start empty.".to_owned())
                        })
                        .or_else(|| {
                            error.downcast_ref::<CheckpointMismatch>().map(|reason| {
                                let detail = match reason {
                                    CheckpointMismatch::Interpreter => "The Python version or platform differs from the saved checkpoint.",
                                    CheckpointMismatch::Binding => "The workspace, tools or runtime differ from the saved checkpoint.",
                                };
                                format!("This Python cell did not run. {detail} To keep the saved variables, reopen the original environment. To start empty, turn off automatic restore in Context → Python.")
                            })
                        })
                        .unwrap_or_else(|| "The model request did not complete.".to_owned()),
                    "error",
                ),
            }
        };
        let mut receipt = totals.receipt(&self.run.id, status, &route, start, &steps);
        if direct {
            receipt["routes"] = json!([]);
            receipt["models"] = json!([]);
            receipt["llm_calls_by_category"] = json!({});
            receipt["tool_calls_by_name"] = json!({});
        }
        let assistant = json!({"role":"assistant","text":text,"run_id":self.run.id,"steps":steps,
            "provider_summaries":totals.provider_summaries,"receipt":receipt});
        let Some((head, ticket)) = self.cursor.lock().unwrap().take() else {
            return;
        };
        let mut provisional = receipt.clone();
        provisional["status"] = "unknown".into();
        provisional["settled"] = false.into();
        provisional["settled_at"] = 0.0.into();
        let saved_receipt = provisional.clone();
        let complete = status == "ok"
            || (status == "cancelled"
                && warning.is_none()
                && !steps.is_empty()
                && history
                    .iter()
                    .skip(user_index + 2)
                    .any(|item| item["role"] == "tool"));
        let snapshot_route = match operation {
            Operation::Model(pin)
                if complete && self.native.catalog.pinned(&pin, &route, &self.sid).is_ok() =>
            {
                Some(pin.projection_route())
            }
            _ => None,
        };
        let recovery = (status == "ok"
            && !direct
            && self.goal_launch.is_null()
            && self.attributed_goal().is_empty())
        .then(|| (self.native.ledger.clone(), self.run.admission.clone()));
        let committed = self
            .native
            .db(move |s| {
                if let Some((ledger, admission)) = recovery {
                    if ledger
                        .stage_reply(&head, &ticket, &admission, &assistant)
                        .is_err()
                    {
                        eprintln!("[op] level=warn source=run event=reply_recovery_unavailable");
                    }
                }
                s.complete_reply_with_receipt(&head, &ticket, &assistant, &saved_receipt)
            })
            .await
            .ok();
        let transcript_saved = committed.is_some();
        let sid = self.sid.clone();
        let run = self.run.clone();
        let proof = receipt.clone();
        let reply = text.clone();
        let durable = self
            .native
            .record(move |ledger| {
                if transcript_saved
                    && ledger
                        .settle(&sid, &run.id, &run.admission, &proof, &reply)
                        .is_ok()
                {
                    return Ok(true);
                }
                ledger.unconfirmed(&sid, &run.id, &run.admission, &proof)?;
                Ok(false)
            })
            .await
            .unwrap_or(false);
        if !durable {
            receipt = provisional;
        }
        let projection = self.native.ledger.clone();
        let admission = self.run.admission.clone();
        let run_id = self.run.id.clone();
        let (appended, evidence_warning) = if let Some(head) = committed {
            let confirmed = receipt.clone();
            self.native
                .db(move |s| {
                    let mut problem = None;
                    if durable {
                        if projection.confirm_reply(&s, &head, &confirmed).is_err() {
                            problem = Some("The transcript and run receipt were saved, but the receipt could not be attached to this chat.");
                            eprintln!(
                                "[op] level=warn source=run event=receipt_projection_unavailable"
                            );
                        } else if let Some(route) = snapshot_route {
                            let mut safe =
                                variant1_host::models::without_attachments(&history[1..]);
                            let saved = if let Some(row) =
                                safe.get_mut(user_index).filter(|row| row["role"] == "user")
                            {
                                row["content"] = Value::String(display);
                                projection.checkpoint_turn(&s, &head, &route, &safe, &run_id, &admission).is_ok()
                            } else {
                                false
                            };
                            if !saved {
                                problem = Some("The transcript and run receipt were saved, but the model checkpoint could not be confirmed. Review the chat before repeating any work.");
                                eprintln!("[op] level=warn source=run event=checkpoint_unavailable");
                            }
                        }
                    }
                    Ok((s.displayed_turn(&first, &head).ok(), problem))
                })
                .await
                .unwrap_or((None, Some("The reply was saved, but the chat view could not be confirmed. Reopen the chat before trying again.")))
        } else {
            (None, None)
        };
        let goal = if direct {
            Value::Null
        } else {
            self.finish_goal(&receipt, durable, text.trim().is_empty())
                .await
                .unwrap_or_default()
        };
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
        if let Some(message) = warning.or(evidence_warning).or_else(|| {
            (!durable).then_some(if transcript_saved {
                "The transcript was saved, but the terminal receipt was not confirmed. Check the saved reply before repeating any work."
            } else {
                "The reply could not be confirmed in the transcript. Check saved replies before repeating any work."
            })
        }) {
            done["persistence_warning"] = message.into();
        }
        done["text"] = text.into();
        done["status"] = status.into();
        done["durable"] = durable.into();
        done["cancelled"] = cancelled.into();
        let settled = settlement::terminal(self.event("run:settled"), &receipt, durable);
        done["receipt"] = receipt;
        eprintln!("[op] level=info source=run event=task:done status={status}");
        let delivered = send(&self.out, done).await.is_ok();
        if let Some(view) = appended {
            self.notify_appended(view);
        }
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
        if durable {
            eprintln!("[op] level=info source=run event=run:settled status={status}");
        } else {
            eprintln!("[op] level=warn source=run event=run:settlement_unknown status=unknown");
        }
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
    fn mention_view(&self, sid: &str, origin: &str) -> bool {
        let listeners = self.listeners.lock().unwrap();
        !self.trial
            && super::windows::inline(&listeners, sid, origin)
            && listeners
                .get(origin)
                .is_some_and(|listener| listener.pinned.is_none() && !listener.out.is_closed())
    }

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
        let Some(_access) = self.claim_window(sid, &peer.id) else {
            let mut denied = rejection("window_not_owner");
            if explicit {
                denied["type"] = "chat:queue_rejected".into();
                denied["accepted"] = false.into();
            }
            return send(&peer.out, denied).await;
        };
        let mentions = draft_references(&msg["references"]);
        let inline = ChatInput::requires_inline(&msg["attachments"]);
        if mentions
            && (!self.mention_view(sid, &peer.id)
                || (bound("attachments")
                    && !inline
                    && !msg["attachments"].as_array().is_some_and(Vec::is_empty)))
        {
            return send(&peer.out, rejection("draft_mention_changed")).await;
        }
        if inline || mentions {
            let current = sid == peer.viewed
                && super::windows::inline(&self.listeners.lock().unwrap(), sid, &peer.id);
            if !current
                || explicit
                || (bound("resume") && msg["resume"] != false)
                || bound("image")
                || (!mentions
                    && bound("references")
                    && !msg["references"].as_array().is_some_and(Vec::is_empty))
                || self.active.lock().unwrap().contains_key(sid)
            {
                return send(&peer.out, rejection("inline_attachments_require_idle_view")).await;
            }
        }
        if msg
            .get("resume")
            .is_some_and(|v| !v.is_null() && v != false)
        {
            return self.recover_answer(peer, msg).await;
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
        if self.catalog.servers.attached(sid)
            && (explicit || self.active.lock().unwrap().contains_key(sid))
        {
            let mut denied = rejection("local_attachment_requires_idle");
            denied["type"] = "chat:queue_rejected".into();
            denied["accepted"] = false.into();
            return send(&peer.out, denied).await;
        }
        if Command::parse(text).is_some() {
            if explicit || self.active.lock().unwrap().contains_key(sid) {
                let mut denied = rejection("command_requires_idle_chat");
                denied["type"] = "chat:queue_rejected".into();
                denied["accepted"] = false.into();
                return send(&peer.out, denied).await;
            }
        } else if !mentions && self.submit_active(peer, sid, msg, explicit).await? {
            return Ok(());
        }
        let Ok(mut guard) = Admission::reserve(self, sid, peer, ticket) else {
            return send(&peer.out, rejection("Chat is busy.")).await;
        };
        if sid == peer.viewed && !explicit {
            guard.direct_main = peer.pinned.is_none();
            guard.speech =
                self.speech
                    .reply(&peer.speech, sid, &guard.run.id, &guard.run.admission);
        }
        tokio::spawn(guard.start_ticket(msg.clone(), peer.origin.clone())).await?;
        Ok(())
    }
}

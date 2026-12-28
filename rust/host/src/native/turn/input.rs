use super::{field, send, Admission, Native, Peer, Prompt, Run};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::Arc;
use variant1_host::sessions::interactive::{Ledger, Pause};

pub(in crate::native) struct Origin {
    ledger: Ledger,
    pub(super) review: super::recovery::Review,
    pub(in crate::native) id: String,
}

impl Origin {
    pub(in crate::native) fn open(ledger: &Ledger) -> Result<Arc<Self>> {
        Ok(Arc::new(Self {
            id: ledger.open_origin()?,
            review: Default::default(),
            ledger: ledger.clone(),
        }))
    }
}

impl Drop for Origin {
    fn drop(&mut self) {
        let _ = self.ledger.retire_origin(&self.id);
    }
}

impl Run {
    fn observed(&self, connection: &str) -> Value {
        json!({"active_run_id":self.id, "active_admission_id":self.admission, "ticket_id":self.ticket,
            "finalizing":self.finalizing, "busy":true, "connection_id":connection})
    }
}

fn queue_error(err: &anyhow::Error) -> &'static str {
    match err.to_string().as_str() {
        "paused_budget_exhausted" => "paused_budget_exhausted",
        "invalid_session_budget" => "invalid_session_budget",
        "stale_queue_revision" => "stale_queue_revision",
        "ticket_not_available" => "ticket_not_available",
        "catalog_update_required" => "catalog_update_required",
        "catalog_repair_required" => "catalog_repair_required",
        "transcript_commit_required" => "transcript_commit_required",
        "legacy_transcript_commit_required" => "legacy_transcript_commit_required",
        "model_selection_required" => "model_selection_required",
        "local_attachment_required" => "local_attachment_required",
        "queue_ticket_not_found" => "queue_ticket_not_found",
        "ticket_not_removable" => "ticket_not_removable",
        "ticket_not_parked" => "ticket_not_parked",
        "stale_run" => "stale_run",
        _ => "queue_unavailable",
    }
}

impl Native {
    pub(in crate::native) async fn record<T: Send + 'static>(
        &self,
        f: impl FnOnce(Ledger) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let ledger = self.ledger.clone();
        tokio::task::spawn_blocking(move || f(ledger)).await?
    }

    fn live_input(&self, sid: &str) -> Option<Run> {
        self.active
            .lock()
            .unwrap()
            .get(sid)
            .filter(|run| !run.ticket.is_empty())
            .cloned()
    }

    fn observed(&self, sid: &str, connection: &str) -> Value {
        self.live_input(sid).map_or_else(
            || json!({"connection_id":connection}),
            |run| run.observed(connection),
        )
    }

    pub(super) async fn submit_active(
        &self,
        peer: &Peer,
        sid: &str,
        msg: &Value,
        explicit: bool,
    ) -> Result<bool> {
        let live = self.live_input(sid);
        if !explicit && live.as_ref().is_none_or(|run| run.owner != peer.id) {
            return Ok(false);
        }
        let gate = match &live {
            Some(run) => Some(run.inputs.clone().lock_owned().await),
            None => None,
        };
        let observed = self
            .live_input(sid)
            .filter(|run| {
                live.as_ref().is_some_and(|initial| {
                    initial.id == run.id && initial.admission == run.admission
                })
            })
            .map(|run| run.observed(&peer.id))
            .unwrap_or_else(|| json!({"connection_id":peer.id}));
        let chat = sid.to_owned();
        let submission = msg.clone();
        let origin = peer.origin.clone();
        let response = self.record(move |ledger|{
            let _gate = gate;
            ledger.enqueue(&chat,&submission,&origin.id,&observed)
        }).await.unwrap_or_else(|_|json!({"type":"chat:queue_rejected","session_id":sid,"ticket_id":msg["ticket_id"],
                    "client_id":msg["client_id"],"request_id":msg["request_id"],"error":"queue_unavailable","accepted":false}));
        send(&peer.out, response).await?;
        Ok(true)
    }

    pub(in crate::native) async fn input_control(
        self: &Arc<Self>,
        peer: &Peer,
        msg: &Value,
    ) -> Result<()> {
        let kind = field(msg, "type");
        let chat = field(msg, "session_id");
        let chat = if chat.is_empty() {
            peer.viewed.as_str()
        } else {
            chat
        };
        let sid = chat.to_owned();
        let request = field(msg, "request_id");
        let visible = self.interactive_chat(chat).await;
        if matches!(kind, "chat:pause" | "chat:resume") {
            let reply = {
                let runs = self.active.lock().unwrap();
                match runs.get(chat).filter(|r| visible && !r.ticket.is_empty()) {
                    Some(r) => r
                        .pause
                        .request(chat, &r.id, &r.admission, msg, r.finalizing),
                    None => Pause::default().request(chat, "", "", msg, false),
                }
            };
            if reply["accepted"] == true {
                self.notify_view(chat, reply.clone(), Some(&peer.id));
            }
            return send(&peer.out, reply).await;
        }
        if kind == "chat:execution:get" {
            let state = self.observed(chat, &peer.id);
            let query = msg.clone();
            let result = if visible && !request.is_empty() {
                self.record(move |ledger| ledger.execution(&sid, &query, &state))
                    .await
                    .ok()
            } else {
                None
            };
            let mut response = result.unwrap_or_else(||{
                let mut response=json!({"type":"chat:execution","session_id":chat,"request_id":request,
                    "error":if visible && !request.is_empty() {"runtime_unavailable"}else{"unknown_session"}});
                if let Some(ticket)=msg["ticket_id"].as_str().filter(|s| !s.is_empty() && s.chars().count()<=96) {
                    response["ticket_id"]=ticket.into();
                    response["submission"]=json!({"ticket_id":ticket,"status":"unknown"});
                }
                response
            });
            if let Some(run) = self.live_input(chat).filter(|r| {
                response["active_run_id"] == r.id && response["active_admission_id"] == r.admission
            }) {
                response["pause"] = run.pause.snapshot(chat, &run.id, &run.admission);
            }
            return send(&peer.out, response).await;
        }
        let operation = kind.rsplit(':').next().unwrap_or_default();
        let ticket = field(msg, "ticket_id").to_owned();
        let revision = msg["expected_revision"].as_u64();
        let mut answer = json!({"type":"chat:queue_result","operation":operation,"session_id":chat,
            "request_id":request,"accepted":false,"queue":null});
        let error = if !visible {
            Some("unknown_session")
        } else if operation == "get" {
            let mut snapshot = self.record(move |ledger| ledger.snapshot(&sid)).await?;
            snapshot["request_id"] = request.into();
            return send(&peer.out, snapshot).await;
        } else if request.is_empty() {
            Some("request_id_required")
        } else if chat != peer.viewed {
            Some("stale_queue_selection")
        } else if let Some(rev) = revision {
            if operation == "remove" {
                match self
                    .record(move |ledger| ledger.remove(&sid, &ticket, rev))
                    .await
                {
                    Ok(snapshot) => {
                        answer["queue"] = snapshot;
                        None
                    }
                    Err(e) => Some(queue_error(&e)),
                }
            } else if let Ok(guard) = Admission::reserve(self, chat, peer, &ticket) {
                let origin = peer.origin.clone();
                let run = guard.run.clone();
                let host = self.clone();
                return tokio::spawn(async move {
                    let app = host.clone();
                    let claim = host
                        .db(move |store| {
                            let _origin = origin;
                            let text = app.ledger.parked_text(&sid, &ticket, rev)?;
                            ensure!(!store.has_ticket(&sid, &ticket)?, "ticket_not_available");
                            super::recovery::guard(&app, &store, &sid)?;
                            if super::Command::parse(&text).is_none() {
                                let view = app.tools.catalog_status(&sid)?;
                                if let Some(reason) = super::catalog_blocker(&view) {
                                    anyhow::bail!(reason)
                                }
                                let route = store
                                    .model_route(&sid)?
                                    .context("model_selection_required")?;
                                app.catalog.pin_for_turn(&store, &sid, &route, None)?;
                            }
                            ensure!(!run.out.is_closed() && !*run.cancel.borrow(), "stale_run");
                            app.ledger
                                .continue_ticket(&sid, &ticket, rev, &run.id, &run.admission)
                        })
                        .await;
                    let key = guard.sid.clone();
                    answer["queue"] = host
                        .record(move |ledger| ledger.snapshot(&key))
                        .await
                        .unwrap_or_default();
                    match claim {
                        Ok(item) => {
                            answer["accepted"] = true.into();
                            if send(&guard.out, answer).await.is_err() {
                                guard.run.cancel.send_replace(true);
                            }
                            let input = Prompt {
                                text: field(&item, "text").into(),
                                attachments: Value::Null,
                                references: Value::Null,
                            };
                            tokio::spawn(guard.run(input));
                            Ok(())
                        }
                        Err(error) => {
                            answer["error"] = queue_error(&error).into();
                            send(&guard.out, answer).await
                        }
                    }
                })
                .await?;
            } else {
                Some("queue_turn_not_started")
            }
        } else {
            Some("stale_queue_revision")
        };
        if let Some(error) = error {
            answer["error"] = error.into();
            if visible {
                let sid = chat.to_owned();
                answer["queue"] = self
                    .record(move |ledger| ledger.snapshot(&sid))
                    .await
                    .unwrap_or_default();
            }
        } else {
            answer["accepted"] = true.into();
        }
        send(&peer.out, answer).await
    }
}

impl Admission {
    pub(super) async fn start_ticket(mut self, msg: Value, origin: Arc<Origin>) {
        if let Some(client) = msg["client_id"]
            .as_str()
            .filter(|id| id.len() <= 256 && !id.chars().any(char::is_control))
        {
            self.client_id = client.to_owned();
        }
        let run = self.run.clone();
        let chat = self.sid.clone();
        let input = Prompt {
            text: field(&msg, "text").into(),
            attachments: msg["attachments"].clone(),
            references: msg["references"].clone(),
        };
        if super::recovery::resume_phrase(&input.text) {
            let sid = chat.clone();
            if self
                .native
                .db(move |s| s.legacy_resume_pending(&sid))
                .await
                .unwrap_or(true)
            {
                let mut reply = self.event("chat:rejected");
                reply["request_id"] = msg["request_id"].clone();
                reply["error"] = "legacy_resume_requires_python".into();
                reply["text"] = "The previous app opens its usual profile. If you used a trial copy, keep both profiles and compare their history and receipts before retrying. Describe new work in a separate message.".into();
                let _ = send(&self.out, reply).await;
                return;
            }
        }
        let result = self
            .native
            .record(move |ledger| {
                let _origin = origin;
                ledger.admit(&chat, &msg, &run.id, &run.admission)
            })
            .await;
        match result {
            Ok(None) => {
                tokio::spawn(self.run(input));
            }
            Ok(Some(reply)) => {
                let _ = send(&self.out, reply).await;
            }
            Err(_) => {
                let mut reply = self.event("chat:rejected");
                reply["error"] = "admission_unavailable".into();
                let _ = send(&self.out, reply).await;
            }
        }
    }

    pub(in crate::native) async fn boundary(&self) -> Result<()> {
        let run = &self.run;
        if let Some(event) = run.pause.boundary(&self.sid, &run.id, &run.admission) {
            self.native
                .notify_view(&self.sid, event.clone(), Some(&run.owner));
            send(&self.out, event).await?;
        }
        let mut cancel = run.cancel.subscribe();
        tokio::select! {
            biased;
            _=cancel.wait_for(|v|*v)=>anyhow::bail!("turn stopped"),
            _=run.pause.wait()=>Ok(()),
        }
    }

    pub(in crate::native) async fn deliver(
        &self,
        history: &mut Vec<Value>,
        response: Option<Value>,
    ) -> Result<bool> {
        let _guard = self.run.inputs.lock().await;
        ensure!(!*self.run.cancel.borrow(), "turn stopped");
        let chat = self.sid.clone();
        let run = self.run.clone();
        let terminal = response.is_some();
        let head = self
            .cursor
            .lock()
            .unwrap()
            .as_ref()
            .context("turn cursor missing")?
            .0
            .clone();
        let assistant = response
            .as_ref()
            .map(|row| field(row, "content").to_owned());
        let ledger = self.native.ledger.clone();
        let index = history
            .len()
            .checked_sub(1)
            .context("missing system prompt")?
            + usize::from(assistant.as_ref().is_some_and(|s| !s.is_empty()));
        let result=self.native.db(move|store|{
            let pending=ledger.claim(&chat,"steer",&run.id,&run.admission)?;
            let pending=if pending.is_none() && terminal {ledger.claim(&chat,"follow_up",&run.id,&run.admission)?} else {pending};
            let Some(mut input)=pending else{return Ok(None)};
            let ticket=field(&input,"ticket_id").to_owned();
            let mut rows=Vec::new();
            if let Some(text)=assistant.filter(|s|!s.is_empty()){
                rows.push(json!({"role":"assistant","text":text,"run_id":run.id,"transcript_id":format!("answer:{}:{}",run.id,ticket)}));
            }
            rows.push(json!({"role":"user","text":input["text"],"ticket_id":ticket,
                "delivery":input["delivery"],"transcript_id":format!("turn:{}:{}",run.id,ticket)}));
            let current=ledger.append_input(&store,&head,&rows,&run.id,&run.admission,index)?;
            input["state"]="running".into();
            input["run_id"]=run.id.into();
            let queue=ledger.snapshot(&chat)?;
            Ok(Some((current,ticket,input,queue)))
        }).await?;
        let Some((head, ticket, input, queue)) = result else {
            if terminal {
                if let Some(run) = self
                    .native
                    .active
                    .lock()
                    .unwrap()
                    .get_mut(&self.sid)
                    .filter(|r| r.id == self.run.id)
                {
                    run.finalizing = true;
                }
            }
            return Ok(false);
        };
        *self.cursor.lock().unwrap() = Some((head, ticket.clone()));
        if let Some(assistant) = response {
            history.push(assistant);
        }
        history.push(json!({"role":"user","content":input["text"]}));
        let size = queue["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|i| i["state"] == "queued")
            .count();
        let mut frame = self.event("chat:queue_progress");
        frame["id"] = ticket.into();
        frame["input"] = input;
        frame["delivery"] = frame["input"]["delivery"].clone();
        frame["queue"] = queue;
        frame["queue_size"] = size.into();
        frame["state"] = "delivered".into();
        self.native.notify_view(&self.sid, frame, None);
        Ok(true)
    }
}

use super::receipts::Totals;
use super::{field, secret, send, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{mpsc, watch};
use variant1_host::models::ToolCall;
use variant1_host::models::{
    AssistantTurn, ChatOptions, Disposition, ModelEvent, PreparedChatRequest, ResponseError,
};
use variant1_host::sessions::SessionHead;
use variant1_runtime::kernel::CellRequest;

#[derive(Clone)]
pub(super) struct Run {
    pub id: String,
    pub admission: String,
    pub ticket: String,
    pub owner: String,
    pub out: mpsc::Sender<Value>,
    pub finalizing: bool,
    pub cancel: watch::Sender<bool>,
}

pub(super) struct Admission {
    native: Arc<Native>,
    sid: String,
    run: Run,
    out: mpsc::Sender<Value>,
}

impl Admission {
    pub fn reserve(native: &Arc<Native>, sid: &str, peer: &Peer, ticket: &str) -> Result<Self> {
        ensure!(!sid.is_empty(), "session required");
        let run = Run {
            id: secret()?,
            finalizing: false,
            admission: secret()?,
            owner: peer.id.clone(),
            out: peer.out.clone(),
            ticket: ticket.into(),
            cancel: watch::channel(false).0,
        };
        let mut active = native.active.lock().unwrap();
        ensure!(
            !*native.stopping.borrow() && !active.contains_key(sid),
            "session busy"
        );
        active.insert(sid.to_owned(), run.clone());
        Ok(Self {
            native: native.clone(),
            sid: sid.into(),
            run,
            out: peer.out.clone(),
        })
    }

    fn event(&self, kind: &str) -> Value {
        json!({"type":kind,"session_id":self.sid,"run_id":self.run.id,"admission_id":self.run.admission,"ticket_id":self.run.ticket})
    }

    async fn begin(&self, text: String) -> Result<(SessionHead, Value, Vec<Value>)> {
        let sid = self.sid.clone();
        let ticket = self.run.ticket.clone();
        let user = json!({"role":"user","text":text,"ticket_id":ticket,"transcript_id":format!("turn:{}",self.run.id)});
        let native = self.native.clone();
        self.native
            .db(move |s| {
                let head = s.head(&sid)?;
                ensure!(!s.has_ticket(&sid, &ticket)?, "duplicate ticket");
                let route = match s.model_route(&sid)? {
                    Some(route) => route,
                    None => {
                        ensure!(
                            head.head_node_id.is_empty() && !native.catalog.default.is_null(),
                            "explicit model selection required"
                        );
                        s.set_model_route(&sid, &native.catalog.default)?;
                        native.catalog.default.clone()
                    }
                };
                let profile = native
                    .catalog
                    .profile_for(&route)
                    .context("route unavailable")?;
                let projection_route = profile.projection_route(field(&route, "provider"), "");
                let mut projection = s.provider_projection(&head, &projection_route)?;
                let Value::Array(mut history) = projection["messages"].take() else {
                    anyhow::bail!("invalid session projection");
                };
                history.push(json!({"role":"user","content":user["text"]}));
                let head = s.append(&head, &[user])?;
                Ok((head, route, history))
            })
            .await
    }

    async fn request(&self, request: PreparedChatRequest) -> Result<AssistantTurn, ResponseError> {
        let (tx, mut rx) = mpsc::channel(32);
        let mut cancel = self.run.cancel.subscribe();
        let response = self.native.client.stream(request, tx, async move {
            let _ = cancel.wait_for(|v| *v).await;
        });
        let report = async {
            while let Some(event) = rx.recv().await {
                if let ModelEvent::Text(token) = event {
                    let mut msg = self.event("token");
                    msg["token"] = token.into();
                    if send(&self.out, msg).await.is_err() {
                        self.run.cancel.send_replace(true);
                        break;
                    }
                }
            }
        };
        let (response, _) = tokio::join!(response, report);
        eprintln!("[op] level=info source=model event=request_complete");
        response
    }

    async fn activity(
        &self,
        event: &str,
        call: &ToolCall,
        execution: &str,
        status: &str,
    ) -> Result<()> {
        let mut note = self.event("activity");
        note["source"] = "chat".into();
        note["event"] = event.into();
        note["tool"] = "ipython".into();
        note["call_id"] = execution.into();
        note["outer_tool_call_id"] = call.id.clone().into();
        note["status"] = status.into();
        note["title"] = "Python".into();
        send(&self.out, note).await
    }

    async fn run_tool(&self, call: &ToolCall, execution: &str) -> Result<Value> {
        let category = call
            .args
            .get("category")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        let code = call
            .args
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let tools = self.native.tools.clone();
        if code.trim().is_empty() {
            let chat = self.sid.clone();
            return tokio::task::spawn_blocking(move || tools.select(&chat, &category)).await?;
        }
        let (cwd, mut namespace) = self.native.workspace(&self.sid).await?;
        let manager = self.native.kernels.clone();
        let chat_id = self.sid.clone();
        let run_id = self.run.id.clone();
        let outer_tool_call_id = call.id.clone();
        let execution_id = execution.to_owned();
        let code = code.to_owned();
        let (request, handler) = tokio::task::spawn_blocking(move || {
            let generation = manager.generation(&chat_id)?;
            namespace["work_scope"]["kernel_generation"] = generation.into();
            let mut request = CellRequest {
                chat_id,
                run_id,
                outer_tool_call_id,
                execution_id,
                generation,
                cwd,
                code,
                timeout: None,
                namespace,
            };
            let handler = tools.prepare(&mut request, &category)?;
            Ok::<_, anyhow::Error>((request, handler))
        })
        .await??;
        ensure!(!*self.run.cancel.borrow(), "request cancelled");
        let (tx, mut events) = mpsc::channel(16);
        let cell = self
            .native
            .kernels
            .execute(request, handler, self.run.cancel.subscribe(), tx);
        let progress = async {
            let mut last = None;
            while let Some(event) = events.recv().await {
                if event["type"] == "done"
                    || last.is_some_and(|at: Instant| at.elapsed().as_millis() < 250)
                {
                    continue;
                }
                let mut update = self.event("activity");
                update["event"] = "tool:progress".into();
                update["source"] = "chat".into();
                update["tool"] = "ipython".into();
                update["call_id"] = execution.into();
                update["status"] = "running".into();
                update["output_type"] = event["type"].clone();
                let _ = self.out.try_send(update);
                last = Some(Instant::now());
            }
        };
        let (result, _) = tokio::join!(cell, progress);
        eprintln!("[op] level=info source=kernel event=kernel:execution_result");
        Ok(result?.to_dict())
    }

    async fn execute(&self, call: &ToolCall, steps: &mut Vec<Value>) -> Result<String> {
        let execution = secret()?;
        self.activity("tool:start", call, &execution, "running")
            .await?;
        let started = Instant::now();
        let result = self.run_tool(call, &execution).await;
        let mut status = match &result {
            Ok(value) if value["schema"] == "variant1.astb.mount-selection.v1" => "ok",
            Ok(value) => field(value, "status"),
            Err(_) => "error",
        };
        if status.is_empty() {
            status = "error";
        }
        let mut step = json!({"kind":"tool","tool":"ipython","call_id":execution,"status":status,
            "label":"Python","duration_ms":started.elapsed().as_millis() as u64});
        if let Ok(value) = &result {
            step["result_preview"] =
                variant1_runtime::display::text(&value["text"], 800, true).into();
        }
        steps.push(step);
        eprintln!("[op] level=info source=tool event=tool:result");
        self.activity("tool:result", call, &execution, status)
            .await?;
        if let Err(error) = &result {
            if error.to_string() == "select build, explore or operate" {
                return Ok(json!({"status":"error","error":{"code":"unknown_category","message":"Select build, explore or operate."}}).to_string());
            }
        }
        let value = result?;
        ensure!(
            value["status"] != "unknown_effect" && value["hard_restarted"] != true,
            "worker did not complete"
        );
        Ok(serde_json::to_string(&value)?)
    }

    async fn generate(
        &self,
        route: &Value,
        history: &mut Vec<Value>,
        steps: &mut Vec<Value>,
        totals: &mut Totals,
    ) -> Result<String> {
        let profile = self
            .native
            .catalog
            .profile_for(route)
            .context("unavailable route")?;
        let mut calls = HashSet::new();
        let options = ChatOptions {
            ipython: true,
            ..ChatOptions::default()
        };
        for _ in 0..64 {
            ensure!(!*self.run.cancel.borrow(), "request cancelled");
            let request = profile
                .prepare(history, &options)
                .map_err(|_| anyhow::anyhow!("invalid request"))?;
            totals.attempts += 1;
            let tick = Instant::now();
            let result = self.request(request).await;
            totals.inference_time += tick.elapsed().as_secs_f64();
            let response = result.map_err(|_| anyhow::anyhow!("model request failed"))?;
            totals.add(&response.usage);
            if let Some(tokens) = response.usage.input_tokens {
                self.native.usage.lock().unwrap().insert(
                    self.sid.clone(),
                    (
                        field(route, "provider").into(),
                        field(route, "model").into(),
                        tokens,
                    ),
                );
            }
            if response.disposition == Disposition::Stop && !response.text.trim().is_empty() {
                return Ok(response.text);
            }
            ensure!(
                response.disposition == Disposition::Tools
                    && !response.tool_calls.is_empty()
                    && response.tool_calls.iter().all(|call| call.valid_ipython()
                        && !call.id.trim().is_empty()
                        && calls.insert(call.id.clone())),
                "malformed, duplicate or incomplete tool request"
            );
            history.push(response.assistant_message());
            for call in response.executable_calls() {
                ensure!(!*self.run.cancel.borrow(), "request cancelled");
                let output = self.execute(call, steps).await?;
                history.push(call.result_message(&output));
            }
        }
        anyhow::bail!("model request limit exceeded")
    }

    async fn run(self, text: String) {
        let Ok((head, route, mut history)) = self.begin(text).await else {
            let mut rejected = self.event("chat:rejected");
            rejected["error"] =
                "Chat, model or ticket unavailable. Refresh the chat before retrying.".into();
            let _ = send(&self.out, rejected).await;
            return;
        };
        if send(&self.out, self.event("start")).await.is_err() {
            self.run.cancel.send_replace(true);
        }
        let mut steps = Vec::new();
        let start = Instant::now();
        let mut totals = Totals::default();
        let result = self
            .generate(&route, &mut history, &mut steps, &mut totals)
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
        } else if let Ok(answer) = result {
            (answer, "ok")
        } else {
            ("The model request did not complete.".to_owned(), "error")
        };
        let receipt = totals.receipt(&self.run.id, status, &route, start, &steps);
        let assistant = json!({"role":"assistant","text":text,"run_id":self.run.id,"steps":steps,"receipt":receipt});
        let ticket = self.run.ticket.clone();
        let saved_receipt = receipt.clone();
        let complete = status == "ok"
            || (status == "cancelled"
                && !steps.is_empty()
                && history.last().is_some_and(|item| item["role"] == "tool"));
        let snapshot_route = self
            .native
            .catalog
            .profile_for(&route)
            .filter(|_| complete)
            .map(|profile| profile.projection_route(field(&route, "provider"), ""));
        let durable = self
            .native
            .db(move |s| {
                let head =
                    s.complete_reply_with_receipt(&head, &ticket, &assistant, &saved_receipt)?;
                if let Some(route) = snapshot_route {
                    if s.checkpoint_turn(&head, &route, &history).is_err() {
                        eprintln!("[op] level=warn source=run event=checkpoint_unavailable");
                    }
                }
                Ok(())
            })
            .await
            .is_ok();
        let mut done = self.event("done");
        done["text"] = text.into();
        done["status"] = status.into();
        done["durable"] = durable.into();
        done["cancelled"] = cancelled.into();
        done["receipt"] = receipt;
        let mut settled = self.event("run:settled");
        settled["status"] = status.into();
        settled["durable"] = durable.into();
        eprintln!("[op] level=info source=run event=task:done status={status}");
        let _ = send(&self.out, done).await;
        let out = self.out.clone();
        drop(self);
        eprintln!("[op] level=info source=run event=run:settled status={status}");
        let _ = send(&out, settled).await;
    }
}

impl Drop for Admission {
    fn drop(&mut self) {
        self.native.active.lock().unwrap().remove(&self.sid);
        self.native.browser.finish(&self.sid, &self.run.id);
        self.native.drained.notify_one();
    }
}

impl Native {
    pub(super) async fn submit(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let sid = field(msg, "session_id");
        let ticket = field(msg, "ticket_id");
        let text = field(msg, "text");
        let rejection = |error: &str| {
            json!({"type":"chat:rejected","session_id":sid,
            "ticket_id":ticket,"request_id":msg["request_id"],"error":error})
        };
        if sid.is_empty()
            || text.is_empty()
            || text.len() > 8 * 1024 * 1024
            || ticket.is_empty()
            || ticket.chars().count() > 96
            || msg
                .get("attachments")
                .is_some_and(|a| !a.as_array().is_some_and(|v| v.is_empty()))
        {
            return send(&peer.out, rejection("Invalid or unsupported chat input.")).await;
        }
        let Ok(guard) = Admission::reserve(self, sid, peer, ticket) else {
            return send(&peer.out, rejection("Chat is busy.")).await;
        };
        tokio::spawn(guard.run(text.to_owned()));
        Ok(())
    }
}

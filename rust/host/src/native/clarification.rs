use super::{field, send, ActiveRuns, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{oneshot, watch};
use tokio::task::spawn_blocking;
use variant1_host::workspace::WorkService;
use variant1_runtime::bridge::Cancellation;
use variant1_runtime::broker::{ToolCall, ToolRegistry};

struct Pending {
    sender: oneshot::Sender<Value>,
    stop: watch::Receiver<bool>,
    cancellation: Cancellation,
}

type Answers = Arc<Mutex<HashMap<String, Pending>>>;

#[derive(Clone)]
pub(super) struct Questions {
    work: WorkService,
    runs: ActiveRuns,
    answers: Answers,
}

struct Answer {
    value: Value,
    sender: Option<oneshot::Sender<Value>>,
}

impl Drop for Answer {
    fn drop(&mut self) {
        if let Some(tx) = self.sender.take() {
            let _ = tx.send(self.value.take());
        }
    }
}

impl Questions {
    pub(super) fn new(work: WorkService, runs: ActiveRuns) -> Result<Self> {
        work.cancel_abandoned_clarifications()?;
        Ok(Self {
            work,
            runs,
            answers: Answers::default(),
        })
    }

    pub(super) fn register(&self, tools: &mut ToolRegistry) -> Result<()> {
        let host = self.clone();
        let descriptor = json!({
            "alias":"ask_user","category_id":"operate","effect_class":"user_interaction",
            "signature":"ask_user(questions)",
            "description":"Ask one to three optional questions about choices that would materially change the task. Each needs a header, question, two to four options with label and description, and optional multiSelect. Returns interaction_id, status and answers keyed by q1, q2 and q3. Only available in an interactive chat.",
            "params":{"questions":{"type":"array","required":true,"minItems":1,"maxItems":3}},
        });
        tools.register(descriptor, move |call, cancel| {
            let host = host.clone();
            Box::pin(async move { tokio::spawn(host.ask(call, cancel)).await? })
        })
    }

    async fn ask(self, call: ToolCall, cancel: Cancellation) -> Result<Value> {
        let chat = call.chat_id.clone();
        let (out, mut stop) = {
            let runs = self.runs.lock().unwrap();
            let run = runs
                .get(&chat)
                .filter(|run| run.id == call.run_id && !run.finalizing && !run.ticket.is_empty())
                .context("ask_user requires an interactive chat")?;
            (run.out.clone(), run.cancel.subscribe())
        };
        ensure!(
            !out.is_closed() && !*stop.borrow() && !cancel.is_cancelled(),
            "chat closed"
        );
        let work = self.work.clone();
        let answers = self.answers.clone();
        let (tx, mut rx) = oneshot::channel();
        let pending_answer = Pending {
            sender: tx,
            stop: stop.clone(),
            cancellation: cancel.clone(),
        };
        let mut request = spawn_blocking(move || {
            let mut pending = answers.lock().unwrap();
            let opened = work.open_clarification(
                &call.chat_id,
                &call.run_id,
                field(&call.origin, "nested_call_id"),
                &call.owner["scope"],
                &call.args["questions"],
            )?;
            if opened.get("status").is_none() {
                let id = field(&opened, "id");
                ensure!(
                    !id.is_empty() && !pending.contains_key(id),
                    "question already pending"
                );
                pending.insert(id.to_owned(), pending_answer);
            }
            Ok::<_, anyhow::Error>(opened)
        })
        .await??;
        if request.get("status").is_some() {
            return Ok(request);
        }
        let id = field(&request, "id").to_owned();
        request["session_id"] = chat.clone().into();
        cancel.set_waiting_for_user(true);
        let status =
            if *stop.borrow() || cancel.is_cancelled() || send(&out, request).await.is_err() {
                "cancelled"
            } else {
                tokio::select! {
                    answer=&mut rx=>{
                        cancel.set_waiting_for_user(false);
                        return Ok(answer?)
                    },
                    _=stop.wait_for(|v|*v)=>"cancelled",
                    _=cancel.cancelled()=>"cancelled",
                    _=out.closed()=>"cancelled",
                    _=tokio::time::sleep(Duration::from_secs(1800))=>"timed_out",
                }
            };
        cancel.set_waiting_for_user(false);
        if let Some(answer) = self.resolve(&chat, &id, status, Value::Null).await? {
            let _ = out.try_send(
                json!({"type":"clarification:closed","id":id,"chat_id":chat,"status":status}),
            );
            drop(answer);
        }
        Ok(tokio::time::timeout(Duration::from_secs(12), rx).await??)
    }

    async fn resolve(
        &self,
        chat: &str,
        id: &str,
        status: &'static str,
        answers: Value,
    ) -> Result<Option<Answer>> {
        let (chat, id, work, pending) = (
            chat.to_owned(),
            id.to_owned(),
            self.work.clone(),
            self.answers.clone(),
        );
        spawn_blocking(move || {
            let mut waiters = pending.lock().unwrap();
            let Some(waiter) = waiters.get(&id) else {
                return Ok(None);
            };
            let terminal = matches!(status, "cancelled" | "timed_out");
            if !terminal && (*waiter.stop.borrow() || waiter.cancellation.is_cancelled()) {
                return Ok(None);
            }
            let resolved = work.resolve_clarification(&chat, &id, status, &answers);
            if terminal && !matches!(resolved, Ok(Some(_))) {
                waiters.remove(&id);
            }
            let Some(value) = resolved? else {
                return Ok(None);
            };
            Ok(Some(Answer {
                value,
                sender: waiters.remove(&id).map(|w| w.sender),
            }))
        })
        .await?
    }

    pub(super) async fn handle(&self, peer: &Peer, msg: &Value) -> Result<()> {
        let chat = match field(msg, "chat_id") {
            "" => &peer.viewed,
            id => id,
        };
        let request: String = field(msg, "request_id").chars().take(200).collect();
        if msg["type"] == "clarification:list" {
            let work = self.work.clone();
            let owner = chat.to_owned();
            let pending = spawn_blocking(move || work.pending_clarifications(&owner)).await??;
            return send(&peer.out,json!({"type":"clarification:snapshot","request_id":request,"chat_id":chat,"pending":pending})).await;
        }
        let id = field(msg, "id");
        let status = if msg["skipped"] == true {
            "skipped"
        } else {
            "answered"
        };
        let result = if msg["skipped"].is_null() || msg["skipped"].is_boolean() {
            self.resolve(chat, id, status, msg["answers"].clone())
                .await?
        } else {
            None
        };
        let mut reply = json!({"type":"clarification:response:ack","id":id,"request_id":request,
            "chat_id":chat,"status":if result.is_some(){"resolved"}else{"stale"}});
        if msg.get("chat_id").is_some() || msg.get("request_id").is_some() {
            send(&peer.out, reply.clone()).await?
        }
        reply["type"] = "clarification:closed".into();
        send(&peer.out, reply).await?;
        drop(result);
        Ok(())
    }
}

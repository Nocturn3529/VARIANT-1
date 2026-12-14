use super::{field, secret, send, Admission, Native, Peer, Prompt, Run};
use crate::native::ActiveRuns;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use variant1_host::workspace::WorkService;
use variant1_runtime::{broker::ToolRegistry, goals};

#[derive(Clone, Default)]
pub(super) struct Binding(Arc<Mutex<Value>>);

impl Binding {
    fn set(&self, binding: Value) {
        *self.0.lock().unwrap() = binding;
    }

    fn get(&self) -> Value {
        self.0.lock().unwrap().clone()
    }
}

pub(in crate::native) fn register(
    registry: &mut ToolRegistry,
    work: WorkService,
    active: ActiveRuns,
) -> Result<()> {
    goals::register(
        registry,
        Arc::new(move |input| {
            let chat = field(input, "chat_id");
            let run = active
                .lock()
                .unwrap()
                .get(chat)
                .cloned()
                .context("missing goal owner")?;
            ensure!(
                input["run_id"] == run.id
                    && !run.ticket.is_empty()
                    && !run.finalizing
                    && !*run.cancel.borrow()
                    && run.model_route.is_object(),
                "goal owner changed"
            );
            let mut request = input.clone();
            let mut bound = run.binding.0.lock().unwrap();
            request["binding"] = bound.clone();
            let result = work.goal(&request)?;
            if input["action"] == "create_goal" {
                let id = field(&result["goal"], "goal_id");
                ensure!(!id.is_empty(), "goal identity unavailable");
                *bound = json!({"goal_id":id,"objective_revision":1,"attributed_id":id});
            }
            if input["action"] != "get_goal" {
                let _ = run.out.try_send(updated(chat, &result["goal"]));
            }
            Ok(result)
        }),
    )
}

fn updated(chat: &str, goal: &Value) -> Value {
    json!({"type":"goal:updated","session_id":chat,"goal":goal})
}

impl Native {
    pub(in crate::native) async fn goal(&self, req: Value) -> Result<Value> {
        let service = self.work.clone();
        tokio::task::spawn_blocking(move || service.goal(&req)).await?
    }

    pub(in crate::native) async fn goal_command(
        self: &Arc<Self>,
        peer: &Peer,
        msg: &Value,
    ) -> Result<()> {
        let chat = field(msg, "session_id");
        let request = field(msg, "request_id");
        let action = match field(msg, "type") {
            "goal:submit" => "submit",
            "goal:control" => "control",
            _ => "current",
        };
        let mut reply = json!({"type":"goal:rejected","request_id":request,"operation":action,
            "schema":"variant1.goal-command.v2","session_id":chat});
        let current = action == "current";
        if !self.interactive_chat(chat).await
            || (!current && request.is_empty())
            || msg["chat_id"]
                .as_str()
                .is_some_and(|id| !id.is_empty() && id != chat)
        {
            reply["reason_code"] = "GoalValidationError".into();
            reply["error"] = "A valid session and request ID are required.".into();
            return send(&peer.out, reply).await;
        }
        let operation = field(msg, "action").to_ascii_lowercase();
        let operation = operation.as_str();
        let launch =
            action == "submit" || (action == "control" && matches!(operation, "resume" | "edit"));
        let _access = if current {
            None
        } else {
            let Some(access) = (!launch || peer.viewed == chat)
                .then(|| self.claim_window(chat, &peer.id))
                .flatten()
            else {
                reply["reason_code"] = "window_not_owner".into();
                reply["error"] = "Use the window that owns this chat.".into();
                return send(&peer.out, reply).await;
            };
            Some(access)
        };
        if action == "control"
            && operation == "resume"
            && !msg["expected_version"].as_i64().is_some_and(|v| v > 0)
        {
            reply["reason_code"] = "GoalValidationError".into();
            reply["error"] = "Check the current goal before resuming.".into();
            return send(&peer.out, reply).await;
        }
        if launch {
            let sid = chat.to_owned();
            let state = self.record(move |ledger| ledger.budget_state(&sid)).await?;
            if let Some(code) = state["budget_blocker"].as_str() {
                reply["reason_code"] = code.into();
                reply["error"] = "Review the session budget before starting a goal.".into();
                return send(&peer.out, reply).await;
            }
        }
        let result=self.goal(json!({"action":action,"chat_id":chat,"request_id":request,
            "operation":operation,"goal_id":msg["goal_id"],"objective":msg["objective"],
            "token_budget":msg["token_budget"],"replace":msg["replace"],"expected_goal_id":msg["expected_goal_id"],
            "expected_version":msg["expected_version"]})).await;
        match result {
            Err(error) => {
                let known = goals::error_code(&error);
                reply["reason_code"] = known.unwrap_or("goal_unavailable").into();
                reply["error"] = if known.is_some() {
                    error.to_string().into()
                } else {
                    "Goal service unavailable.".into()
                };
                send(&peer.out, reply).await
            }
            Ok(goal) => {
                reply["type"] = if current {
                    "goal:current"
                } else {
                    "goal:accepted"
                }
                .into();
                reply["result"] = json!({"goal":goal});
                send(&peer.out, reply).await?;
                if !current {
                    self.notify_view(chat, updated(chat, &goal), None);
                }
                if launch
                    && goal["status"] == "active"
                    && (action != "submit"
                        || (goal["request_id"] == request && goal["submission_pending"] == true))
                {
                    self.schedule_goal(chat, &peer.id, &peer.out, field(&goal, "goal_id"));
                }
                Ok(())
            }
        }
    }

    pub(super) fn schedule_goal(
        self: &Arc<Self>,
        chat: &str,
        owner: &str,
        out: &mpsc::Sender<Value>,
        goal_id: &str,
    ) {
        if goal_id.is_empty() || out.is_closed() || *self.stopping.borrow() {
            return;
        }
        let (native, sid, owner, out, goal) = (
            Arc::downgrade(self),
            chat.to_owned(),
            owner.to_owned(),
            out.clone(),
            goal_id.to_owned(),
        );
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            let Some(host) = native.upgrade() else { return };
            if out.is_closed() || *host.stopping.borrow() {
                return;
            }
            if host.launch_goal(&sid, &owner, &out, &goal).await.is_err() {
                eprintln!("[op] level=warn source=goal event=launch_unavailable");
            }
        });
    }

    async fn launch_goal(
        self: &Arc<Self>,
        sid: &str,
        owner: &str,
        out: &mpsc::Sender<Value>,
        goal_id: &str,
    ) -> Result<()> {
        let chat = sid.to_owned();
        let id = goal_id.to_owned();
        let ledger = self.ledger.clone();
        let work = self.work.clone();
        let prepared = self
            .db(move |store| {
                if !ledger.budget_state(&chat)?["budget_blocker"].is_null()
                    || store.is_gateway(&chat)?
                    || store
                        .get_session_metadata(&chat)?
                        .is_none_or(|m| m["archived"] != false)
                    || ledger.snapshot(&chat)?["items"]
                        .as_array()
                        .is_none_or(|rows| !rows.is_empty())
                {
                    return Ok(Value::Null);
                }
                work.goal(&json!({"action":"prepare","chat_id":chat,"expected_goal_id":id}))
            })
            .await?;
        if prepared.is_null() || out.is_closed() {
            return Ok(());
        }
        let ticket = format!("goal-{}", secret()?);
        let Ok(mut turn) = Admission::reserve_for(self, sid, owner, out, &ticket) else {
            return Ok(());
        };
        let chat = sid.to_owned();
        let run = turn.run.clone();
        let msg = json!({"session_id":chat,"ticket_id":ticket,"source":prepared["source"],"text":prepared["display"]});
        let result = self
            .record(move |ledger| ledger.admit_goal(&chat, &msg, &run.id, &run.admission))
            .await?;
        ensure!(result.is_none(), "goal ticket already submitted");
        turn.goal_launch = prepared;
        let input = Prompt {
            text: field(&turn.goal_launch, "display").into(),
            attachments: Value::Null,
            references: Value::Null,
        };
        turn.run(input).await;
        Ok(())
    }
}

impl Run {
    pub(super) fn bind(
        &self,
        work: &WorkService,
        chat: &str,
        launch: &Value,
        user: &mut Value,
        system: &mut Value,
    ) -> Result<()> {
        let note = if launch.is_object() {
            ensure!(work.goal(&json!({"action":"admit","chat_id":chat,"run_id":self.id,
                "goal_id":launch["goal_id"],"submission":launch["submission"],
                "objective_revision":launch["binding"]["objective_revision"],"expected_version":launch["goal"]["version"]}))?==true,"stale goal");
            self.binding.set(launch["binding"].clone());
            user["origin"] = json!({"kind":"goal","goal_id":launch["goal_id"],
                "event":if launch["submission"]==true{"submission"}else{"continuation"}});
            field(launch, "text").to_string()
        } else {
            let binding = work.goal(&json!({"action":"binding","chat_id":chat}))?;
            self.binding.set(binding.clone());
            if field(&binding, "attributed_id").is_empty() {
                return Ok(());
            }
            let current = work.goal(&json!({"action":"current","chat_id":chat}))?;
            ensure!(current["goal_id"] == binding["goal_id"], "goal changed");
            goals::current_objective_note(&current)?
        };
        let text = system["content"].as_str().context("missing instructions")?;
        system["content"] = format!("{text}\n\n{note}").into();
        Ok(())
    }
}

impl Admission {
    pub(in crate::native) fn attributed_goal(&self) -> String {
        field(&self.run.binding.get(), "attributed_id").to_owned()
    }

    pub(in crate::native) async fn chargeable_goal(&self) -> Result<String> {
        let goal = self.attributed_goal();
        if !goal.is_empty()
            && self
                .native
                .goal(json!({"action":"chargeable","chat_id":self.sid,"goal_id":goal}))
                .await?
                == true
        {
            return Ok(goal);
        }
        Ok(String::new())
    }

    pub(in crate::native) async fn charge(
        &self,
        goal: &str,
        attempt: u64,
        delta: i64,
    ) -> Result<()> {
        if goal.is_empty() || delta == 0 {
            return Ok(());
        }
        let response = self
            .native
            .goal(json!({"action":"charge","chat_id":self.sid,"goal_id":goal,
            "usage_key":format!("{}:{}:{attempt}",self.sid,self.run.id),"delta":delta}))
            .await?;
        if response["goal"]["goal_id"] == goal {
            let view = self
                .native
                .goal(json!({"action":"current","chat_id":self.sid}))
                .await?;
            if view["goal_id"] == goal {
                self.native
                    .notify_view(&self.sid, updated(&self.sid, &view), None);
            }
        }
        Ok(())
    }

    pub(super) async fn goal_failed(&self) {
        let launch = &self.goal_launch;
        if launch.is_null() {
            return;
        }
        let admitted = self.run.binding.get().is_object();
        if let Ok(view) = self
            .native
            .goal(
                json!({"action":if admitted {"turn_finished"}else{"launch_failed"},
            "chat_id":self.sid,"run_id":self.run.id,"goal_id":launch["goal_id"],
            "expected_version":launch["goal"]["version"],"source":launch["source"],
            "objective_revision":launch["binding"]["objective_revision"],"error":true}),
            )
            .await
        {
            self.native
                .notify_view(&self.sid, updated(&self.sid, &view), None);
        }
    }

    pub(super) async fn finish_goal(
        &self,
        receipt: &Value,
        durable: bool,
        empty: bool,
    ) -> Result<Value> {
        let binding = self.run.binding.get();
        let id = field(&binding, "attributed_id");
        let status = field(receipt, "status");
        let view = if self.goal_launch.is_object() {
            self.native.goal(json!({"action":"turn_finished","chat_id":self.sid,
                "run_id":self.run.id,"goal_id":id,"objective_revision":binding["objective_revision"],
                "source":self.goal_launch["source"],"receipt":receipt,"error":status=="error"||!durable,
                "cancelled":status=="cancelled","metadata":{"_terminal_status":status,
                "_terminal_reply_empty":empty,"reason":receipt["terminal_reason"]}})).await?
        } else {
            self.native
                .goal(json!({"action":"current","chat_id":self.sid}))
                .await?
        };
        if !view.is_null() {
            self.native
                .notify_view(&self.sid, updated(&self.sid, &view), None);
        }
        Ok(view)
    }
}

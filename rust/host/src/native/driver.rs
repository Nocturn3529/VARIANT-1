mod correction;
mod observation;
mod outcome;
mod plan;
mod summary;
pub(super) use outcome::Outcome;
pub(super) use plan::PlanNotice;

use super::catalog::RoutePin;
use super::receipts::Totals;
use super::turn::Admission;
use super::{field, secret, send, usage, Native};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{mpsc, watch};
use variant1_host::models::ToolCall;
use variant1_host::models::{
    AssistantTurn, ChatClient, Disposition, ModelEvent, PreparedChatRequest, RequestKind,
    ResponseError, ResponsesReplay,
};
use variant1_host::sessions::ModelSwitch;
use variant1_runtime::kernel::CellRequest;

pub(super) struct Worker {
    pub source: &'static str,
    pub key: String,
    pub cwd: PathBuf,
    pub namespace: Value,
    pub job: Option<Value>,
}

enum Surface<'a> {
    Chat(&'a Admission),
    Worker(&'a Worker),
}

struct ModelCall<'a> {
    native: &'a Native,
    pin: &'a RoutePin,
    replay: &'a ResponsesReplay,
    policy: &'a super::recovery::Policy,
    sid: &'a str,
    run_id: &'a str,
    source: &'a str,
    cancel: &'a watch::Sender<bool>,
    chat: Option<&'a Admission>,
    switch: Option<&'a Arc<ModelSwitch>>,
}

impl ModelCall<'_> {
    async fn request(
        &self,
        client: &ChatClient,
        route: &Value,
        request: PreparedChatRequest,
        record: &mut usage::Recording,
        streams: &mut summary::Streams<'_>,
    ) -> Result<AssistantTurn, ResponseError> {
        let mut generation = self.native.catalog.model_generation();
        let current = || {
            self.native
                .catalog
                .pinned(self.pin, route, self.sid)
                .map(|_| ())
                .map_err(|_| ResponseError::Configuration)
        };
        if let Some(switch) = self.switch {
            let switch = switch.clone();
            if !self
                .native
                .db(move |s| s.model_switch_current(&switch))
                .await
                .unwrap_or(false)
                || *self.cancel.borrow()
            {
                return Err(ResponseError::Cancelled);
            }
        }
        current()?;
        let (tx, mut rx) = mpsc::channel(32);
        let mut cancel = self.cancel.subscribe();
        let response = client.stream_checked(
            request,
            tx,
            async move {
                let _ = cancel.wait_for(|v| *v).await;
            },
            current,
        );
        let report = async {
            while let Some(event) = rx.recv().await {
                if let ModelEvent::Usage(sample) = &event {
                    record.observe(sample);
                } else {
                    record.output_started = true;
                    record.generated_content |= !matches!(event, ModelEvent::ToolActivity(_));
                }
                if field(route, "provider")
                    == variant1_host::credentials::subscription::google::PROVIDER
                    && self.native.catalog.google().is_none()
                {
                    rx.close();
                    return Err(ResponseError::Configuration);
                }
                let latest = self.native.catalog.model_generation();
                if self.pin.connection().is_some_and(|s| !s.live()) {
                    rx.close();
                    return Err(ResponseError::Cancelled);
                }
                if !generation.ptr_eq(&latest) {
                    if let Err(error) = current() {
                        rx.close();
                        return Err(error);
                    }
                    generation = latest;
                }
                streams.append(&event);
                if let ModelEvent::Text(token) = event {
                    record.first_token();
                    let Some(chat) = self.chat else { continue };
                    let mut msg = chat.event("token");
                    msg["token"] = token.into();
                    if send(&chat.out, msg).await.is_err() {
                        self.cancel.send_replace(true);
                        break;
                    }
                }
            }
            Ok(())
        };
        let (response, visibility) = tokio::join!(response, report);
        eprintln!("[op] level=info source=model event=request_complete");
        visibility?;
        current()?;
        response
    }

    async fn complete(
        &self,
        route: &Value,
        history: &[Value],
        totals: &mut Totals,
        kind: RequestKind,
        mut calls: Option<&mut correction::Run>,
    ) -> Result<AssistantTurn> {
        ensure!(!*self.cancel.borrow(), "request cancelled");
        let connection = self.pin.connection();
        let lease = if route["mode"] == "local" && connection.is_none() {
            let mut cancel = self.cancel.subscribe();
            Some(tokio::select! {
                biased;
                _ = cancel.wait_for(|v| *v) => anyhow::bail!("request cancelled"),
                result = self.native.catalog.local.acquire(field(route, "model")) => result?,
            })
        } else {
            None
        };
        let catalog = &self.native.catalog;
        let epoch = catalog.model_generation();
        let snapshot = catalog.pinned(self.pin, route, self.sid)?;
        let plan = snapshot.request_plan(kind, route, history)?;
        let (prepared, count) = if let Some(local) =
            lease.as_ref().filter(|_| self.switch.is_none())
        {
            self.native
                .recovery
                .admit(self.policy, route, &local.profile, catalog)?;
            let request = local
                .profile
                .prepare_with_replay(history, &plan.options, self.replay)?;
            let mut cancel = self.cancel.subscribe();
            let count = tokio::select! {
                biased;
                _ = cancel.wait_for(|v| *v) => anyhow::bail!("request cancelled"),
                result = local.count_prompt(&request) => result?,
            };
            catalog.pinned(self.pin, route, self.sid)?;
            (Some(request), count)
        } else {
            (None, None)
        };
        let admitted = plan.admit(count)?;
        let snapshot = if self.chat.is_some()
            && (variant1_host::credentials::subscription::supported(field(route, "provider"))
                || snapshot
                    .resolve(route)
                    .is_some_and(|model| model.profile.is_xai_subscription()))
        {
            let mut cancel = self.cancel.subscribe();
            tokio::select! {
                biased;
                _ = cancel.wait_for(|v| *v) => anyhow::bail!("request cancelled"),
                result = self.native.refresh_account(field(route,"provider"), &epoch) => result?,
            }
            catalog.pinned(self.pin, route, self.sid)?
        } else {
            snapshot
        };
        let client = match connection {
            Some(server) => server.client().clone(),
            None => match lease.as_ref().and_then(|lease| lease.borrowed_client()) {
                Some(verified) => verified,
                None => self.native.catalog.client()?,
            },
        };
        let profile = match (connection, &lease) {
            (Some(server), _) => server.profile(),
            (None, Some(lease)) => &lease.profile,
            (None, None) => &snapshot.request_profile(route, self.sid).await?,
        };
        ensure!(!*self.cancel.borrow(), "request cancelled");
        if let Some(run) = calls.as_deref() {
            run.check_account(profile)?;
        }
        let permit =
            self.native
                .recovery
                .admit(self.policy, route, profile, &self.native.catalog)?;
        let request = match prepared {
            Some(request) => request,
            None if self.chat.is_some()
                && matches!(kind, RequestKind::Chat | RequestKind::PlainChat)
                && summary::available(route, &Value::Null) =>
            {
                profile.prepare_interactive(history, &admitted.options, self.replay)?
            }
            None => profile.prepare_with_replay(history, &admitted.options, self.replay)?,
        };
        let receipt = request.response_receipt();
        let goal = match self.chat {
            Some(chat) => chat.chargeable_goal().await?,
            None => String::new(),
        };
        ensure!(!*self.cancel.borrow(), "request cancelled");
        let correction = calls.as_deref().is_some_and(correction::Run::sending);
        let mut record = self
            .native
            .telemetry
            .begin(usage::Request {
                sid: self.sid,
                run_id: self.run_id,
                goal_id: &goal,
                source: self.source,
                correction,
                route,
                profile,
                history,
                prepared: &request,
                admitted: &admitted,
            })
            .await;
        ensure!(
            kind != RequestKind::Compaction || record.has_receipt(),
            "summary request already used or usage unavailable"
        );
        ensure!(
            record.has_receipt() || !correction,
            "correction receipt unavailable"
        );
        self.native.notify(self.sid, record.manifest(), None);
        let tick = Instant::now();
        let mut streams = summary::Streams::new(
            self.chat.filter(|_| kind != RequestKind::Compaction),
            route,
            &request,
            totals.attempts + 1,
            &totals.provider_summaries,
        );
        let attempted = !*self.cancel.borrow();
        let result = if !attempted {
            Err(ResponseError::Cancelled)
        } else {
            totals.attempts += 1;
            self.request(&client, route, request, &mut record, &mut streams)
                .await
        };
        let account = correction::Account::from_profile(profile);
        drop(lease);
        totals.inference_time += tick.elapsed().as_secs_f64();
        let outcome = match calls.as_deref_mut() {
            Some(run) => run.classify(result.as_ref().map_err(|err| *err), history),
            None => Outcome::classify(result.as_ref().map_err(|err| *err), None),
        };
        let rows = streams.finish(outcome).await;
        let no_content = !record.generated_content && rows.is_empty();
        totals.provider_summaries.extend(rows);
        let before_output = !record.output_started;
        let measured = result
            .as_ref()
            .map(|turn| turn.usage)
            .unwrap_or_else(|_| record.partial_usage());
        let (frame, recorded) = self
            .native
            .telemetry
            .finish(record, &measured, outcome)
            .await;
        if attempted {
            let cost = frame["usage"]["cost_usd"]
                .as_f64()
                .or_else(|| (route["provider"] == "local").then_some(0.0));
            totals.add(&measured, &frame, cost);
        }
        if self.chat.is_some() && outcome.succeeded() {
            self.native.usage.lock().unwrap().insert(
                self.sid.to_owned(),
                super::input_meter::Sample::measured(route, &admitted, &frame),
            );
        }
        let offer = permit.finish(
            &self.native.catalog,
            &frame,
            &receipt.borrow(),
            result.as_ref().err().copied(),
            connection.is_none()
                && self.chat.is_some()
                && totals.attempts == 1
                && before_output
                && !*self.cancel.borrow(),
            history,
        );
        let goal_tokens = variant1_runtime::goals::goal_tokens(&frame["usage"]);
        self.native.notify(self.sid, frame, None);
        if let Some(offer) = offer {
            self.native.notify(self.sid, offer, None);
        }
        if let Some(chat) = self.chat.filter(|_| !goal.is_empty()) {
            chat.charge(&goal, totals.attempts, goal_tokens).await?;
        }
        let response = result.map_err(|err| {
            PlanNotice::from_response(field(route, "provider"), err, &receipt.borrow())
                .map(anyhow::Error::msg)
                .unwrap_or_else(|| anyhow::anyhow!("model request failed"))
        })?;
        if !outcome.succeeded() {
            if let Some(run) = calls.filter(|_| recorded && no_content && !*self.cancel.borrow()) {
                run.consider(outcome, &response, account);
            }
            return Err(outcome.into());
        }
        Ok(response)
    }
}

impl Native {
    pub(super) async fn summarize_for_switch(
        &self,
        guard: &Admission,
        switch: &Arc<ModelSwitch>,
        request: &str,
        route: &Value,
        pin: &RoutePin,
        prompt: &[Value],
    ) -> Result<String> {
        use sha2::{Digest, Sha256};
        let sid = switch.head().session_id.as_str();
        let mut digest = Sha256::new();
        digest.update(b"variant1.model_switch.summary.v1\0");
        serde_json::to_writer(&mut digest, &(sid, request))?;
        let signature = format!("{:x}", digest.finalize());
        let operation = format!("compact_{}", &signature[..32]);
        let policy = self.recovery.policy();
        let replay = ResponsesReplay::default();
        let call = ModelCall {
            native: self,
            pin,
            replay: &replay,
            policy: &policy,
            sid,
            run_id: &operation,
            source: "compaction",
            cancel: &guard.run.cancel,
            chat: None,
            switch: Some(switch),
        };
        let mut totals = Totals::default();
        let response = call
            .complete(route, prompt, &mut totals, RequestKind::Compaction, None)
            .await?;
        ensure!(
            response.disposition == Disposition::Stop
                && response.tool_calls.is_empty()
                && !response.text.trim().is_empty(),
            "incomplete model summary"
        );
        Ok(response.text)
    }

    pub(super) async fn gateway_completion(
        &self,
        chat: &str,
        run_id: &str,
        cancel: &watch::Sender<bool>,
        route: &Value,
        history: &[Value],
        totals: &mut Totals,
    ) -> Result<String> {
        let policy = self.recovery.policy();
        let pin = self.catalog.pin(None, route)?;
        let replay = ResponsesReplay::default();
        let request = ModelCall {
            native: self,
            pin: &pin,
            replay: &replay,
            policy: &policy,
            sid: chat,
            run_id,
            source: "gateway",
            cancel,
            chat: None,
            switch: None,
        };
        let response = request
            .complete(route, history, totals, RequestKind::Gateway, None)
            .await?;
        ensure!(
            response.disposition == Disposition::Stop
                && response.tool_calls.is_empty()
                && !response.text.trim().is_empty(),
            "messaging reply unavailable"
        );
        Ok(response.text)
    }
}

pub(super) struct Driver<'a> {
    native: &'a Native,
    sid: &'a str,
    run_id: &'a str,
    cancel: &'a watch::Sender<bool>,
    surface: Surface<'a>,
}

impl<'a> Driver<'a> {
    pub(super) fn interactive(
        native: &'a Native,
        sid: &'a str,
        run_id: &'a str,
        cancel: &'a watch::Sender<bool>,
        chat: &'a Admission,
    ) -> Self {
        Self {
            native,
            sid,
            run_id,
            cancel,
            surface: Surface::Chat(chat),
        }
    }
    pub(super) fn worker(
        native: &'a Native,
        sid: &'a str,
        run_id: &'a str,
        cancel: &'a watch::Sender<bool>,
        worker: &'a Worker,
    ) -> Self {
        Self {
            native,
            sid,
            run_id,
            cancel,
            surface: Surface::Worker(worker),
        }
    }
    fn chat(&self) -> Option<&'a Admission> {
        match self.surface {
            Surface::Chat(chat) => Some(chat),
            Surface::Worker(_) => None,
        }
    }

    async fn activity(
        &self,
        event: &str,
        call: &ToolCall,
        execution: &str,
        status: &str,
    ) -> Result<()> {
        let Some(chat) = self.chat() else {
            return Ok(());
        };
        let mut note = chat.event("activity");
        note["source"] = "chat".into();
        note["event"] = event.into();
        note["tool"] = "ipython".into();
        note["call_id"] = execution.into();
        note["outer_tool_call_id"] = call.id.clone().into();
        note["status"] = status.into();
        note["title"] = "Python".into();
        send(&chat.out, note).await
    }

    async fn run_tool(
        &self,
        call: &ToolCall,
        execution: &str,
        route: &Value,
    ) -> Result<(Value, Option<String>)> {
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
        let assignment = match self.surface {
            Surface::Chat(_) => None,
            Surface::Worker(spec) => Some((spec.source, spec.key.clone())),
        };
        if code.trim().is_empty() {
            let chat = self.sid.to_owned();
            let selection = tokio::task::spawn_blocking(move || match assignment {
                None => tools.select(&chat, &category),
                Some((source, key)) => tools.select_worker(&chat, &category, source, &key),
            })
            .await??;
            return Ok((selection, None));
        }
        let (cwd, mut namespace) = match self.surface {
            Surface::Chat(admission) => {
                let (cwd, mut namespace) = self.native.workspace(self.sid).await?;
                let goal = admission.attributed_goal();
                if !goal.is_empty() {
                    namespace["work_scope"]["goal_id"] = goal.into();
                }
                (cwd, namespace)
            }
            Surface::Worker(spec) => (spec.cwd.clone(), spec.namespace.clone()),
        };
        namespace["host_fanout"] = self.native.policy.fanout(route).into();
        let manager = self.native.kernels.clone();
        let chat_id = self.sid.to_owned();
        let run_id = self.run_id.to_owned();
        let outer_tool_call_id = call.id.clone();
        let execution_id = execution.to_owned();
        let code = code.to_owned();
        let (request, handler, mount) = tokio::task::spawn_blocking(move || {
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
            let cell = match assignment {
                None => tools.prepare_cell(&mut request, &category)?,
                Some((source, key)) => {
                    tools.prepare_worker_cell(&mut request, &category, source, &key)?
                }
            };
            let mount = cell
                .category_changed
                .then(|| observation::mounted(&request.namespace));
            Ok::<_, anyhow::Error>((request, cell.handler, mount))
        })
        .await??;
        ensure!(!*self.cancel.borrow(), "request cancelled");
        let (tx, mut events) = mpsc::channel(16);
        let cell = self
            .native
            .kernels
            .execute(request, handler, self.cancel.subscribe(), tx);
        let progress = async {
            let mut last = None;
            while let Some(event) = events.recv().await {
                if event["type"] == "done"
                    || last.is_some_and(|at: Instant| at.elapsed().as_millis() < 250)
                {
                    continue;
                }
                let Some(chat) = self.chat() else { continue };
                let mut update = chat.event("activity");
                update["event"] = "tool:progress".into();
                update["source"] = "chat".into();
                update["tool"] = "ipython".into();
                update["call_id"] = execution.into();
                update["status"] = "running".into();
                update["output_type"] = event["type"].clone();
                let _ = chat.out.try_send(update);
                last = Some(Instant::now());
            }
        };
        let (result, _) = tokio::join!(cell, progress);
        eprintln!("[op] level=info source=kernel event=kernel:execution_result");
        let result = result?;
        let conclusion = result.conclusion(self.sid, execution).map(str::to_owned);
        let mut body = result.to_dict();
        if conclusion.is_none() && body["terminate"] != true {
            if let Some(mount) = mount {
                body["mount"] = mount;
            }
        }
        Ok((body, conclusion))
    }

    async fn execute(
        &self,
        call: &ToolCall,
        steps: &mut Vec<Value>,
        route: &Value,
    ) -> Result<(Value, Option<String>)> {
        let execution = secret()?;
        let images = self.chat().map(|chat| chat.images());
        if let Some(images) = images {
            images.begin(&execution, &call.id);
        }
        self.activity("tool:start", call, &execution, "running")
            .await?;
        let permit = if let Some(chat) = self.chat() {
            let sid = self.sid.to_owned();
            let run = chat.run.clone();
            let name = call.id.clone();
            let args = Value::Object(call.args.clone());
            let cell = execution.clone();
            Some(
                self.native
                    .record(move |ledger| {
                        ledger.reserve_cell(
                            &sid,
                            &run.id,
                            &run.admission,
                            &name,
                            "ipython",
                            &args,
                            &cell,
                        )
                    })
                    .await?,
            )
        } else {
            None
        };
        let started = Instant::now();
        let (result, conclusion) = match self.run_tool(call, &execution, route).await {
            Ok((result, conclusion)) => (Ok(result), conclusion),
            Err(error) => (Err(error), None),
        };
        let image = images.and_then(|slot| slot.take(&execution));
        let mut status = match &result {
            Ok(value) if value["schema"] == "variant1.astb.mount-selection.v1" => "ok",
            Ok(value) => field(value, "status"),
            Err(_) => "error",
        };
        if status.is_empty() {
            status = "error";
        }
        let mut recording_error = result.as_ref().ok().and_then(|v| {
            (v["ledger"]["error"] == "cell_settlement_unconfirmed")
                .then_some("cell_settlement_unconfirmed")
        });
        if let Some(permit) = permit {
            let state = match status {
                "ok" | "completed" | "succeeded" => "succeeded",
                "unknown_effect" => "unknown_effect",
                _ if result.as_ref().is_ok_and(|v| v["hard_restarted"] == true) => "unknown_effect",
                _ => "failed",
            };
            let label = status.to_owned();
            let duration = started.elapsed().as_millis() as u64;
            if self
                .native
                .record(move |ledger| ledger.finish_call(permit, state, &label, duration))
                .await
                .is_err()
            {
                recording_error.get_or_insert("tool_receipt_unconfirmed");
                status = "unknown_effect";
            }
        }
        let mut step = json!({"kind":"tool","tool":"ipython","call_id":execution,"status":status,
            "label":"Python","duration_ms":started.elapsed().as_millis() as u64});
        if let Some(code) = recording_error {
            step["recording_error"] = code.into();
        } else if let Ok(value) = &result {
            step["result_preview"] =
                variant1_runtime::display::text(&value["text"], 800, true).into();
        }
        steps.push(step);
        eprintln!("[op] level=info source=tool event=tool:result");
        self.activity("tool:result", call, &execution, status)
            .await?;
        ensure!(recording_error.is_none(), "tool recording incomplete");
        if let Err(error) = &result {
            if let Some(message) = correction::category_error(call, self.chat().is_none(), error) {
                return Ok((message, None));
            }
        }
        let failed = !matches!(status, "ok" | "completed" | "succeeded");
        let value = result?;
        ensure!(
            value["status"] != "unknown_effect" && value["hard_restarted"] != true,
            "worker did not complete"
        );
        let observation = observation::for_model(value);
        let mut message = call
            .result_with_attachments(&serde_json::to_string(&observation)?, image.as_slice())
            .context("invalid tool observation")?;
        if failed {
            message["is_error"] = true.into();
        }
        Ok((message, conclusion))
    }

    async fn child_messages(&self, history: &mut Vec<Value>) -> Result<Vec<Value>> {
        let Surface::Worker(Worker { job: Some(job), .. }) = self.surface else {
            return Ok(Vec::new());
        };
        let rows = self
            .native
            .child_request(json!({"action":"messages","job":job}))
            .await?;
        let mut ids = Vec::new();
        for row in rows.as_array().context("invalid child inbox")? {
            ensure!(
                row["direction"] == "parent_to_child",
                "invalid parent message"
            );
            let message = format!("Message from the parent agent\n{}", field(row, "text"));
            history.push(json!({"role":"user","content":message}));
            ids.push(row["message_id"].clone());
        }
        Ok(ids)
    }

    pub(super) async fn generate(
        &self,
        pin: &RoutePin,
        route: &Value,
        history: &mut Vec<Value>,
        steps: &mut Vec<Value>,
        totals: &mut Totals,
    ) -> Result<String> {
        let mut calls = correction::Run::default();
        let replay = ResponsesReplay::default();
        let policy = self.native.recovery.policy();
        let kind = match self.surface {
            Surface::Chat(_) => RequestKind::Chat,
            Surface::Worker(_) => RequestKind::Worker,
        };
        let _pin = self.native.kernels.pin_chat(self.sid)?;
        let mut incoming = self.child_messages(history).await?;
        for _ in 0..64 {
            if let Some(chat) = self.chat() {
                chat.boundary().await?;
                chat.deliver(history, None).await?;
            }
            let corrected = calls.request(history);
            let response = ModelCall {
                native: self.native,
                pin,
                replay: &replay,
                policy: &policy,
                sid: self.sid,
                run_id: self.run_id,
                source: match self.surface {
                    Surface::Chat(_) => "chat",
                    Surface::Worker(worker) => worker.source,
                },
                cancel: self.cancel,
                chat: self.chat(),
                switch: None,
            }
            .complete(
                route,
                corrected.as_deref().unwrap_or(history),
                totals,
                kind,
                Some(&mut calls),
            )
            .await;
            if response.is_err() && calls.pending() {
                continue;
            }
            let response = response?;
            if let Surface::Worker(Worker { job: Some(job), .. }) = self.surface {
                if !incoming.is_empty() {
                    self.native
                        .child_request(json!({"action":"ack","job":job,"message_ids":incoming}))
                        .await?;
                }
            }
            let (text, assistant, concluded) =
                if response.disposition == Disposition::Stop && !response.text.trim().is_empty() {
                    let assistant = response.assistant_message();
                    (response.text, assistant, false)
                } else {
                    ensure!(
                        response.disposition == Disposition::Tools,
                        "expected tool request"
                    );
                    history.push(response.assistant_message());
                    let mut conclusions = Vec::new();
                    for call in response.executable_calls() {
                        self.native.catalog.pinned(pin, route, self.sid)?;
                        if let Some(chat) = self.chat() {
                            chat.boundary().await?;
                        }
                        ensure!(!*self.cancel.borrow(), "request cancelled");
                        let (message, conclusion) = self.execute(call, steps, route).await?;
                        history.push(message);
                        if let Some(text) = conclusion {
                            conclusions.push(format!("[ipython] {text}"));
                        }
                    }
                    if conclusions.is_empty() || conclusions.len() != response.tool_calls.len() {
                        incoming = self.child_messages(history).await?;
                        continue;
                    }
                    self.native.catalog.pinned(pin, route, self.sid)?;
                    let text = if response.text.trim().is_empty() {
                        conclusions.join("\n\n")
                    } else {
                        response.text
                    };
                    let assistant = json!({"role":"assistant","content":text});
                    (text, assistant, true)
                };
            if let Some(chat) = self.chat() {
                chat.boundary().await?;
                if chat.deliver(history, Some(assistant)).await? {
                    continue;
                }
            } else if matches!(self.surface, Surface::Worker(Worker { job: Some(_), .. })) {
                history.push(assistant);
                incoming = self.child_messages(history).await?;
                if !incoming.is_empty() {
                    continue;
                }
            }
            ensure!(!*self.cancel.borrow(), "request cancelled");
            totals.concluded = concluded;
            return Ok(text);
        }
        anyhow::bail!("model request limit exceeded")
    }
}

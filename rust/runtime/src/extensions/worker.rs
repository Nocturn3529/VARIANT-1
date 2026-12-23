mod contract;
mod ledger;
mod process;

#[cfg(test)]
mod tests;

use super::{catalog, Extensions};
use crate::artifacts::files::{regular_or_missing, Directory};
use crate::bridge::Cancellation;
use crate::broker::{is_unknown_effect, unknown_effect, ToolCall};
use anyhow::{bail, ensure, Context, Result};
use contract::{required, Grant, Invocation};
use process::Worker;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::sync::{Arc, Mutex};
use tokio::sync::{watch, OwnedRwLockReadGuard, RwLock, Semaphore};
use tokio::task::spawn_blocking;

const MAX_MESSAGE: usize = 4 << 20;

struct Flight {
    chat: String,
    cancel: watch::Sender<bool>,
    done: watch::Sender<Option<Result<Value>>>,
}
impl Flight {
    fn new(chat: &str) -> Self {
        Self {
            chat: chat.to_owned(),
            cancel: watch::channel(false).0,
            done: watch::channel(None).0,
        }
    }
    async fn result(&self) -> Result<Value> {
        let mut rx = self.done.subscribe();
        let output = rx.wait_for(Option::is_some).await?;
        match output.as_ref().context("missing plugin result")? {
            Ok(value) => Ok(value.clone()),
            Err(error) if is_unknown_effect(error) => Err(unknown_effect(error.to_string())),
            Err(error) => Err(anyhow::Error::msg(error.to_string())),
        }
    }
}

#[derive(Default)]
struct State {
    closing: bool,
    generation: u64,
    workers: Vec<Arc<Worker>>,
    pending: HashMap<String, Arc<Flight>>,
    aliases: HashMap<(String, String), String>,
    retired: HashSet<String>,
}

struct Owner(File);

impl Drop for Owner {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

struct Activity {
    _owner: Arc<Owner>,
    _guard: OwnedRwLockReadGuard<()>,
}

struct Host {
    extensions: Extensions,
    state: Mutex<State>,
    slots: Semaphore,
    reconciliation: Value,
    owner: Arc<Owner>,
    activity: Arc<RwLock<()>>,
}

#[derive(Clone)]
pub struct PluginWorkers(Arc<Host>);

struct Submission {
    handle: Value,
    flight: Arc<Flight>,
    replayed: bool,
}

struct CancelOnDrop(Option<Arc<Flight>>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(flight) = &self.0 {
            flight.cancel.send_replace(true);
        }
    }
}

impl PluginWorkers {
    pub fn open(extensions: Extensions) -> Result<Self> {
        let path = Directory::open(&extensions.root.join("workers"), true)?
            .path
            .join("owner.lock");
        regular_or_missing(&path)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let owner = options.open(path)?;
        owner
            .try_lock()
            .context("plugin worker ledger already owned")?;
        let owner = Arc::new(Owner(owner));
        let reconciliation = ledger::initialize(&extensions)?;
        Ok(Self(Arc::new(Host {
            extensions,
            state: Mutex::default(),
            slots: Semaphore::new(8),
            reconciliation,
            owner,
            activity: Arc::default(),
        })))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn activity(&self) -> Result<Activity> {
        Ok(Activity {
            _owner: self.0.owner.clone(),
            _guard: self
                .0
                .activity
                .clone()
                .try_read_owned()
                .context("plugin workers are shutting down")?,
        })
    }

    pub fn state(&self) -> Value {
        let state = self.lock();
        json!({"started":!state.closing,"workers":state.workers.iter().filter(|w|!w.stopped()).map(|w|w.state()).collect::<Vec<_>>(),
            "inflight":state.pending.len(),"last_reconciliation":self.0.reconciliation})
    }
    pub fn operation(&self, id: &str) -> Result<Value> {
        ledger::inspect(&self.0.extensions, id)
    }
    pub fn operations(&self, limit: usize) -> Result<Vec<Value>> {
        ledger::operations(&self.0.extensions, limit)
    }

    pub fn cancel(&self, id: &str) -> bool {
        let state = self.lock();
        let mut aliases = state
            .aliases
            .iter()
            .filter(|((_, alias), _)| alias == id)
            .map(|(_, owner)| owner.as_str());
        let operation = aliases.next().unwrap_or(id);
        if aliases.next().is_some() || (operation != id && state.pending.contains_key(id)) {
            return false;
        }
        if let Some(flight) = state.pending.get(operation) {
            return !flight.cancel.send_replace(true);
        }
        false
    }

    pub fn cancel_chat(&self, chat: &str) -> Result<usize> {
        catalog::validate_chat(chat)?;
        let (_activity, count) = {
            let mut state = self.lock();
            ensure!(!state.closing, "plugin workers are shutting down");
            let activity = self.activity()?;
            state.retired.insert(chat.to_owned());
            let count = state
                .pending
                .values()
                .filter(|flight| flight.chat == chat && !flight.cancel.send_replace(true))
                .count();
            (activity, count)
        };
        ledger::retire_chat(&self.0.extensions, chat)?;
        Ok(count)
    }

    pub fn cancel_websocket(
        &self,
        chat: &str,
        request_id: &str,
        operation_id: &str,
    ) -> Result<bool> {
        ensure!(!chat.trim().is_empty(), "chat attachment is required");
        ensure!(
            !request_id.trim().is_empty() || !operation_id.trim().is_empty(),
            "target_request_id or operation_id is required"
        );
        let alias = (chat.to_owned(), request_id.to_owned());
        let (id, flight) = {
            let state = self.lock();
            let id = if request_id.is_empty() {
                operation_id
            } else {
                let Some(owner) = state.aliases.get(&alias) else {
                    return Ok(false);
                };
                if !operation_id.is_empty() && owner != operation_id {
                    return Ok(false);
                }
                owner.as_str()
            };
            let Some(flight) = state.pending.get(id).filter(|flight| flight.chat == chat) else {
                return Ok(false);
            };
            (id.to_owned(), flight.clone())
        };
        if !ledger::websocket_pending(&self.0.extensions, &id, chat)? {
            return Ok(false);
        }
        let state = self.lock();
        if (!request_id.is_empty() && state.aliases.get(&alias) != Some(&id))
            || !state
                .pending
                .get(&id)
                .is_some_and(|pending| Arc::ptr_eq(pending, &flight))
        {
            return Ok(false);
        }
        Ok(!flight.cancel.send_replace(true))
    }

    pub async fn shutdown(&self) {
        let (flights, workers) = {
            let mut state = self.lock();
            state.closing = true;
            let flights = state.pending.values().cloned().collect::<Vec<_>>();
            for flight in &flights {
                flight.cancel.send_replace(true);
            }
            (flights, state.workers.clone())
        };
        for flight in flights {
            let _ = flight.result().await;
        }
        let mut joins = tokio::task::JoinSet::new();
        for worker in workers {
            joins.spawn(async move { worker.shutdown().await });
        }
        while joins.join_next().await.is_some() {}
        let _drained = self.0.activity.write().await;
        self.lock().workers.clear();
    }

    fn worker(&self, request: &Invocation) -> Result<Arc<Worker>> {
        let mut state = self.lock();
        ensure!(!state.closing, "plugin workers are shutting down");
        state.workers.retain(|w| !w.stopped());
        if let Some(worker) = state
            .workers
            .iter()
            .find(|w| w.digest == request.digest && w.kind == request.kind && w.available())
        {
            return Ok(worker.clone());
        }
        state.generation += 1;
        let worker = Arc::new(Worker::spawn(
            self.0.extensions.clone(),
            request,
            state.generation,
        )?);
        state.workers.push(worker.clone());
        Ok(worker)
    }

    async fn change(
        &self,
        id: &str,
        old: &'static str,
        status: &'static str,
        dispatch: Option<(u64, Grant)>,
        value: Value,
    ) -> Result<Value> {
        let ext = self.0.extensions.clone();
        let id = id.to_owned();
        let activity = self.activity()?;
        spawn_blocking(move || {
            let _activity = activity;
            ledger::transition(&ext, &id, old, status, dispatch, value)
        })
        .await?
    }

    async fn finish(
        &self,
        request: &Invocation,
        id: &str,
        dispatched: bool,
        error: Value,
    ) -> Result<Value> {
        let target = if dispatched && !request.safe() {
            "unknown_effect"
        } else {
            "failed"
        };
        self.settle(request, id, dispatched, target, error).await
    }

    async fn settle(
        &self,
        request: &Invocation,
        id: &str,
        dispatched: bool,
        target: &'static str,
        mut payload: Value,
    ) -> Result<Value> {
        if request.kind == "messaging_adapters" {
            ledger::redact(&mut payload, &request.arguments);
        }
        let previous = if dispatched { "dispatched" } else { "prepared" };
        let row = self
            .change(id, previous, target, None, payload)
            .await
            .map_err(|err| {
                if dispatched && !request.safe() {
                    ledger::uncertain(id)
                } else {
                    err
                }
            })?;
        ledger::receipt(&row, false)
    }

    async fn execute(
        &self,
        request: Invocation,
        id: &str,
        mut cancel: watch::Receiver<bool>,
    ) -> Result<Value> {
        let cancelled = || json!({"code":"cancelled","message":"plugin invocation was cancelled"});
        let _slot = tokio::select! {
            _=async { let _ = cancel.wait_for(|flag|*flag).await; }=>return self.finish(&request,id,false,cancelled()).await,
            slot=self.0.slots.acquire()=>slot?
        };
        let ext = self.0.extensions.clone();
        let key = id.to_owned();
        let row = spawn_blocking(move || ledger::inspect(&ext, &key)).await??;
        if ledger::terminal(&row) {
            return ledger::receipt(&row, true);
        }
        if row["status"] == "dispatched" && !request.safe() {
            return Err(ledger::uncertain(id));
        }
        ensure!(
            row["status"] == "prepared",
            "plugin invocation is already dispatched"
        );
        let mut launches = 0;
        let mut retries = 0;
        loop {
            if *cancel.borrow() {
                return self.finish(&request, id, false, cancelled()).await;
            }
            let grant = request.grant();
            let ext = self.0.extensions.clone();
            let stop = cancel.clone();
            let valid =
                spawn_blocking(move || grant.check_source(&ext, &|| *stop.borrow())).await?;
            if *cancel.borrow() {
                return self.finish(&request, id, false, cancelled()).await;
            }
            if !matches!(valid, Ok(true)) {
                return self.finish(&request, id, false, ledger::expired()).await;
            }
            let correlation = ledger::random_id("invoke-")?;
            let frame = match process::frame(&request, &correlation) {
                Ok(frame) => frame,
                Err(e) => {
                    return self
                        .finish(
                            &request,
                            id,
                            false,
                            json!({"code":"invalid_input","message":e.to_string()}),
                        )
                        .await
                }
            };
            let start = async {
                let worker = self.worker(&request)?;
                worker.ready().await?;
                Ok::<_, anyhow::Error>(worker)
            };
            let worker = tokio::select! {
                biased;
                _=async { let _ = cancel.wait_for(|flag|*flag).await; }=>return self.finish(&request,id,false,cancelled()).await,
                result=start=>match result {
                    Ok(worker)=>worker,
                    Err(_) if launches==0=>{launches+=1;continue;}
                    Err(e)=>return self.finish(&request,id,false,json!({"code":"PluginWorkerLost","message":e.to_string()})).await
                }
            };
            let admitted = self
                .change(
                    id,
                    "prepared",
                    "dispatched",
                    Some((worker.generation, request.grant())),
                    Value::Null,
                )
                .await?;
            if ledger::terminal(&admitted) {
                return ledger::receipt(&admitted, false);
            }
            if *cancel.borrow() {
                return self.finish(&request, id, true, cancelled()).await;
            }
            let response = worker
                .request(correlation, frame, request.deadline, cancel.clone())
                .await;
            if *cancel.borrow() {
                return self.finish(&request, id, true, cancelled()).await;
            }
            match response {
                Ok(mut reply) => {
                    let (status, payload) = if reply["ok"] == true {
                        ("succeeded", reply["result"].take())
                    } else {
                        ("failed", reply["error"].take())
                    };
                    return self.settle(&request, id, true, status, payload).await;
                }
                Err(e) => {
                    let error = json!({"code":"PluginWorkerLost","message":e.to_string()});
                    if request.safe() && retries == 0 {
                        let retried = self
                            .change(id, "dispatched", "prepared", None, error)
                            .await?;
                        if ledger::terminal(&retried) {
                            return ledger::receipt(&retried, false);
                        }
                        retries += 1;
                        continue;
                    }
                    return self.finish(&request, id, true, error).await;
                }
            }
        }
    }

    async fn schedule(
        &self,
        chat: &str,
        args: &Value,
        context: &Value,
        kind: &'static str,
    ) -> Result<Submission> {
        let preparation = {
            let state = self.lock();
            ensure!(!state.closing, "plugin workers are shutting down");
            ensure!(!state.retired.contains(chat), "extension chat is retired");
            self.activity()?
        };
        let ext = self.0.extensions.clone();
        ensure!(
            ext.python.is_some(),
            "plugin execution requires a configured Python interpreter"
        );
        let (owner, args, context) = (chat.to_owned(), args.clone(), context.clone());
        let (request, row) = spawn_blocking(move || {
            let _activity = preparation;
            let request = Invocation::resolve(&ext, &owner, &args, context, kind)?;
            let row = ledger::prepare(&ext, &request)?;
            Ok::<_, anyhow::Error>((request, row))
        })
        .await??;
        let id = required(&row, "operation_id")?.to_owned();
        let alias = &request.request_id;
        let handle = json!({"schema":"variant1.plugin-operation-handle.v1","accepted":true,"operation_id":id,"request_id":alias,
            "package_id":request.id,"package_digest":request.digest,"contribution_id":request.contribution,
            "effect_class":request.effect,"status":row["status"],"terminal":ledger::terminal(&row)});
        let mut state = self.lock();
        ensure!(!state.closing, "plugin workers are shutting down");
        ensure!(!state.retired.contains(chat), "extension chat is retired");
        let activity = self.activity()?;
        let alias_key = (chat.to_owned(), alias.clone());
        ensure!(
            alias.is_empty()
                || alias == &id
                || (!state.pending.contains_key(alias)
                    && state
                        .aliases
                        .get(&alias_key)
                        .is_none_or(|owner| owner == &id)),
            "request id is already attached to another plugin operation"
        );
        if ledger::terminal(&row) {
            let flight = Arc::new(Flight::new(chat));
            flight.done.send_replace(Some(ledger::receipt(&row, true)));
            return Ok(Submission {
                handle,
                flight,
                replayed: true,
            });
        }
        if !alias.is_empty() {
            state.aliases.insert(alias_key, id.clone());
        }
        if let Some(flight) = state.pending.get(&id) {
            return Ok(Submission {
                handle,
                flight: flight.clone(),
                replayed: true,
            });
        }
        let flight = Arc::new(Flight::new(chat));
        state.pending.insert(id.clone(), flight.clone());
        let worker = flight.clone();
        let host = self.clone();
        tokio::spawn(async move {
            let _activity = activity;
            let result = host.execute(request, &id, worker.cancel.subscribe()).await;
            {
                let mut state = host.lock();
                state.aliases.retain(|_, operation| operation != &id);
                state.pending.remove(&id);
            }
            drop(host);
            worker.done.send_replace(Some(result));
        });
        Ok(Submission {
            handle,
            flight,
            replayed: false,
        })
    }

    pub async fn submit(&self, chat: &str, args: &Value, context: &Value) -> Result<Value> {
        Ok(self
            .schedule(chat, args, context, "capabilities")
            .await?
            .handle)
    }

    async fn invoke_kind(
        &self,
        chat: &str,
        args: &Value,
        context: &Value,
        kind: &'static str,
        cancel: Option<&Cancellation>,
    ) -> Result<Value> {
        ensure!(
            !cancel.is_some_and(Cancellation::is_cancelled),
            "plugin invocation was cancelled"
        );
        let submission = self.schedule(chat, args, context, kind).await?;
        let flight = submission.flight;
        let mut guard = CancelOnDrop(Some(flight.clone()));
        let result = if let Some(cancel) = cancel {
            tokio::select! {
                biased;
                _=cancel.cancelled()=>{
                    flight.cancel.send_replace(true);
                    flight.result().await
                }
                result=flight.result()=>result
            }
        } else {
            flight.result().await
        };
        guard.0 = None;
        let mut receipt = result?;
        if submission.replayed {
            receipt["replayed"] = true.into();
        }
        Ok(receipt)
    }

    pub async fn invoke(&self, chat: &str, args: &Value, context: &Value) -> Result<Value> {
        self.invoke_kind(chat, args, context, "capabilities", None)
            .await
    }

    pub async fn invoke_messaging(
        &self,
        chat: &str,
        args: &Value,
        context: &Value,
    ) -> Result<Value> {
        self.invoke_kind(chat, args, context, "messaging_adapters", None)
            .await
    }

    pub async fn connector(
        &self,
        call: &ToolCall,
        args: &Value,
        cancel: &Cancellation,
    ) -> Result<Value> {
        ensure!(
            !self.lock().closing && !cancel.is_cancelled(),
            "plugin invocation was cancelled"
        );
        let id = required(args, "package_id")?;
        let hash = required(args, "package_digest")?;
        let method = required(args, "method")?;
        if method == "invoke" {
            let scope = &call.owner["scope"];
            let origin = &call.origin;
            let context = json!({"schema":"variant1.plugin-context.v1","chat_id":call.chat_id,"run_id":call.run_id,
                "outer_tool_call_id":origin["outer_tool_call_id"],"cell_execution_id":origin["cell_execution_id"],
                "nested_call_id":origin["nested_call_id"],"principal_actor_id":scope["principal_actor_id"].as_str().unwrap_or_default(),
                "workspace_root_ids":call.workspace_root_ids,
                "kernel_generation":call.generation.to_string(),"catalog_release_id":scope["catalog_release_id"],"work_scope":scope});
            let mut args = args.clone();
            if args["request_id"].as_str().is_none_or(str::is_empty) {
                args["request_id"] = origin["nested_call_id"].clone();
            }
            return self
                .invoke_kind(&call.chat_id, &args, &context, "capabilities", Some(cancel))
                .await;
        }
        let ext = self.0.extensions.clone();
        let (chat, id, hash, args) = (
            call.chat_id.clone(),
            id.to_owned(),
            hash.to_owned(),
            args.clone(),
        );
        let result = spawn_blocking(move || {
            let rows = ext.list_contributions(&id, &chat)?;
            ensure!(
                    rows.iter()
                        .any(|entry| entry["kind"] == "capabilities"
                            && entry["package_digest"] == hash),
                    "plugin package grant expired"
                );
            match required(&args, "method")? {
                "inspect" => {
                    let mut item = ext.inspect(&id, "", &hash)?;
                    item["contributions"] = Value::Array(rows);
                    Ok(item)
                }
                "read_resource" => {
                    let contribution = required(&args, "contribution_id")?;
                    let mut item = rows
                        .into_iter()
                        .find(|entry| {
                            entry["kind"] == "skills"
                                && entry["id"] == contribution
                                && entry["package_digest"] == hash
                        })
                        .context("unknown skill contribution")?;
                    item["package_id"] = id.into();
                    catalog::resource(&ext.root, &item, required(&args, "resource")?)
                }
                _ => bail!("unsupported plugin method"),
            }
        })
        .await??;
        ensure!(!cancel.is_cancelled(), "plugin invocation was cancelled");
        Ok(result)
    }
}

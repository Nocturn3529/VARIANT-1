pub mod changes;
mod descriptors;
mod fanout;
mod headless;
mod inventory;
mod mutations;
mod patch;
mod receipts;
mod retirement;
mod session;
pub use headless::worker_runtime_id;

use crate::artifact_tools::{self, ArtifactTools};
use crate::artifacts::ArtifactStore;
use crate::bridge::{Cancellation, InvokeFuture, InvokeHandler};
use crate::catalog::{Catalog, Mount};
use crate::coding::{CodingConfig, CodingRuntime};
use crate::commands::{self, Commands};
use crate::execution::{AdmissionLimits, ExecutionService};
use crate::execution_store::{normalize_scope, paths, ExecutionStore};
use crate::files::{self, Files, PatchAuthorization};
use crate::kernel::{CellRequest, KernelManager, KernelTarget};
use anyhow::{bail, ensure, Context, Result};
use receipts::Receipts;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::{RwLock, Semaphore};
use tokio::task::{spawn_blocking, JoinSet};

type Handler = Arc<dyn Fn(ToolCall, Cancellation) -> InvokeFuture + Send + Sync>;
type Approval = Arc<dyn Fn(&ToolCall) -> bool + Send + Sync>;

#[derive(Debug)]
struct UnknownEffect(String);

impl std::fmt::Display for UnknownEffect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UnknownEffect {}

pub fn unknown_effect(message: impl Into<String>) -> anyhow::Error {
    UnknownEffect(message.into()).into()
}

pub fn is_unknown_effect(error: &anyhow::Error) -> bool {
    error.is::<UnknownEffect>()
}

struct ReceiptMetadata {
    value: Value,
    terminate: bool,
}

#[derive(Clone)]
pub struct ToolCall {
    pub alias: String,
    pub args: Value,
    pub chat_id: String,
    pub run_id: String,
    pub generation: u64,
    pub cwd: PathBuf,
    pub origin: Value,
    pub owner: Value,
    pub dispatch: Value,
    pub workspace_revision: u64,
    pub workspace_root_ids: Value,
    metadata: Arc<OnceLock<ReceiptMetadata>>,
    route: Option<mutations::Route>,
    overlay_revision: u64,
}

impl ToolCall {
    pub fn set_receipt_metadata(&self, metadata: Value) -> Result<()> {
        self.set_metadata(metadata, false)
    }

    pub(crate) fn conclude_connector(&self, projection: &str, observation: String) -> Result<()> {
        ensure!(
            self.alias == "remote_handle_dispatch"
                && self.args["handle"]["service"] == "connectors"
                && self.args["method"] == "invoke"
                && self.args["arguments"]["conclude"] == true
                && !observation.is_empty()
                && observation.chars().count() <= 4000,
            "invalid connector conclusion"
        );
        self.set_metadata(
            json!({"projection":projection,"concluded":true,"terminal_observation":observation}),
            true,
        )
    }

    fn set_metadata(&self, metadata: Value, terminate: bool) -> Result<()> {
        ensure!(metadata.is_object(), "expected receipt metadata object");
        self.metadata
            .set(ReceiptMetadata {
                value: metadata,
                terminate,
            })
            .map_err(|_| anyhow::anyhow!("receipt metadata was already assigned"))
    }
}

#[derive(Default)]
pub struct ToolRegistry {
    pub(crate) connector_catalog: Option<crate::catalog::ConnectorCatalog>,
    worker: Option<crate::mutation_worker::MutationWorkerClient>,
    descriptors: Vec<Value>,
    handlers: HashMap<String, Handler>,
    session_methods: std::collections::BTreeMap<String, session::Method>,
    remote: HashMap<String, (Handler, Approval)>,
    approve: Option<Approval>,
    review: Option<patch::Review>,
    artifact_work: Option<artifact_tools::ArtifactWork>,
    artifact_jobs: Option<artifact_tools::ArtifactWork>,
    limits: AdmissionLimits,
    execution_paths: Option<paths::Selection>,
}

impl ToolRegistry {
    pub fn register(
        &mut self,
        descriptor: Value,
        handler: impl Fn(ToolCall, Cancellation) -> InvokeFuture + Send + Sync + 'static,
    ) -> Result<()> {
        let name = descriptor["alias"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("capability alias missing")?;
        ensure!(
            !self.handlers.contains_key(name)
                && !matches!(name, "remote_handle_dispatch" | "toolbelt" | "apply_patch"),
            "duplicate or reserved host capability"
        );
        self.handlers.insert(name.to_owned(), Arc::new(handler));
        self.descriptors.push(descriptor);
        Ok(())
    }
    pub fn approve_patch(&mut self, policy: impl Fn(&ToolCall) -> bool + Send + Sync + 'static) {
        self.approve = Some(Arc::new(policy));
    }

    pub fn artifact_work(&mut self, work: artifact_tools::ArtifactWork) {
        self.artifact_work = Some(work);
    }

    pub fn artifact_jobs(&mut self, enqueue: artifact_tools::ArtifactWork) {
        self.artifact_jobs = Some(enqueue);
    }

    pub fn register_handles(
        &mut self,
        service: &str,
        handler: impl Fn(ToolCall, Cancellation) -> InvokeFuture + Send + Sync + 'static,
        control: impl Fn(&ToolCall) -> bool + Send + Sync + 'static,
    ) -> Result<()> {
        ensure!(
            !service.is_empty()
                && service.trim() == service
                && !matches!(service, "execution" | "artifacts")
                && !self.remote.contains_key(service),
            "duplicate or reserved handle service"
        );
        self.remote
            .insert(service.into(), (Arc::new(handler), Arc::new(control)));
        Ok(())
    }

    pub fn execution_paths(&mut self, data_root: &Path, installed: bool) -> Result<CodingConfig> {
        ensure!(
            self.execution_paths.is_none(),
            "execution paths already selected"
        );
        let (paths, coding) = paths::resolve(data_root, installed)?;
        self.execution_paths = Some(paths);
        Ok(coding)
    }

    pub fn execution_limits(&mut self, limits: AdmissionLimits) {
        self.limits = limits;
    }
}

struct Host {
    manager: KernelManager,
    artifacts: Arc<ArtifactStore>,
    execution: Arc<ExecutionService>,
    coding: OnceLock<CodingRuntime>,
    journal: PathBuf,
    catalog: Catalog,
    headless: Catalog,
    child: Option<Catalog>,
    child_context: Option<Catalog>,
    mutations: Option<mutations::Engine>,
    registry: ToolRegistry,
    receipts: Receipts,
    tracking: retirement::Tracking,
    fanout: usize,
    closing: AtomicBool,
    _owner: paths::Owner,
}

impl Host {
    fn apply_patch(
        &self,
        call: &ToolCall,
        cancelled: &dyn Fn() -> bool,
        apply: impl FnOnce() -> Result<Value>,
    ) -> Result<Value> {
        let Some(coding) = self.coding.get().filter(|_| !cancelled()) else {
            return apply();
        };
        let observation =
            coding.begin_review_observation(&call.cwd, &call.owner["scope"], &call.cwd);
        let mut patch = apply()?;
        let review = match observation {
            Ok(None) => return Ok(patch),
            Ok(Some(token)) if !cancelled() => coding
                .finish_review_observation(&token, "apply_patch", &call.args)
                .map(|result| result["review"]["review_id"].clone())
                .ok(),
            _ => None,
        };
        let meta = &mut patch["receipt_metadata"];
        if let Some(id) = review {
            if id.is_string() {
                meta["coding_review_id"] = id;
            }
        } else {
            meta["coding_review_status"] = json!("unavailable");
        }
        Ok(patch)
    }
}

#[derive(Clone)]
pub struct ToolRuntime(Arc<Host>);

pub struct PreparedCell {
    pub handler: Arc<dyn InvokeHandler>,
    pub category_changed: bool,
}

impl ToolRuntime {
    pub fn open(root: &Path, instance_id: &str, manager: &KernelManager) -> Result<Self> {
        Self::with_registry(root, instance_id, manager, ToolRegistry::default())
    }

    pub fn with_registry(
        root: &Path,
        instance_id: &str,
        manager: &KernelManager,
        mut registry: ToolRegistry,
    ) -> Result<Self> {
        ensure!(
            registry.approve.is_none() || registry.review.is_none(),
            "conflicting patch policies"
        );
        let data = root.join("data");
        let astb = data.join("astb");
        ensure!(
            root.is_absolute() && manager.owns(&astb, instance_id),
            "kernel and tool host storage must match"
        );
        let owner = paths::Owner::acquire(&astb.join("kernel-tool-receipts.sqlite3.owner.lock"))
            .context("tool host storage already owned")?;
        let artifacts = manager.artifacts()?;
        let store = Arc::new(ExecutionStore::host(
            &data,
            registry.execution_paths.take(),
            artifacts.clone(),
        )?);
        let journal = data.join("file-patches");
        let mut descriptors = descriptors::build();
        descriptors.push(if registry.artifact_work.is_some() {
            artifact_tools::descriptor_with_work()
        } else {
            artifact_tools::descriptor()
        });
        descriptors.append(&mut registry.descriptors);
        session::extend(&mut descriptors, &registry, false)?;
        let storage = registry
            .worker
            .as_ref()
            .map(|_| crate::mutation::storage::Storage::open(&astb))
            .transpose()?;
        let catalog = Catalog::configured(&astb, descriptors.clone(), storage.clone())?;
        if let Some(lookup) = registry.connector_catalog.take() {
            catalog.set_connector_catalog(lookup)?;
        }
        let mutations = registry
            .worker
            .take()
            .zip(storage)
            .map(|(worker, storage)| {
                mutations::Engine::new(worker, storage, &catalog, artifacts.clone())
            });
        let mut restricted: Vec<_> = descriptors
            .iter()
            .filter(|d| headless::allowed(d))
            .cloned()
            .collect();
        let headless = Catalog::for_worker(&astb, restricted.clone())?;
        let mut child_context = None;
        let child = if registry.session_methods.values().any(|method| method.child) {
            session::extend(&mut restricted, &registry, true)?;
            let previous = Catalog::for_worker(&astb, restricted.clone())?;
            if registry.session_methods.contains_key("context")
                && registry.remote.contains_key("context")
            {
                let session = restricted
                    .iter_mut()
                    .find(|d| d["alias"] == "session")
                    .context("missing child session")?;
                session["methods"].as_array_mut().context("missing child session methods")?.push(
                    json!({"name":"context","signature":"context(view_id='')","effect_class":"read",
                        "description":"Capture this child's committed evidence or reopen its frozen view. Use status, read, search, expand and refresh on the handle.",
                        "params":{"view_id":{"type":"string","default":""}}}),
                );
                child_context = Some(Catalog::for_worker(&astb, restricted)?);
            }
            Some(previous)
        } else {
            None
        };
        registry.descriptors = descriptors;
        let receipts = Receipts::open(&astb.join("kernel-tool-receipts.sqlite3"))?;
        let recovery = store.reconcile_stale_backends(instance_id)?;
        let execution = Arc::new(
            ExecutionService::new(store, instance_id)?
                .with_admission_limits(registry.limits)
                .with_recovery_report(recovery),
        );
        Files::recover_patches(&journal)?;
        Ok(Self(Arc::new(Host {
            manager: manager.clone(),
            artifacts,
            execution,
            coding: OnceLock::new(),
            journal,
            catalog,
            headless,
            child,
            child_context,
            mutations,
            registry,
            receipts,
            tracking: retirement::Tracking::default(),
            fanout: manager.fanout(),
            closing: AtomicBool::new(false),
            _owner: owner,
        })))
    }

    pub fn execution(&self) -> Arc<ExecutionService> {
        self.0.execution.clone()
    }

    pub fn set_coding(&self, coding: CodingRuntime) -> Result<()> {
        ensure!(
            coding.owns(&self.0.artifacts, &self.0.execution),
            "coding service belongs to another tool runtime"
        );
        self.0
            .coding
            .set(coding)
            .map_err(|_| anyhow::anyhow!("coding service already assigned"))
    }

    pub fn descriptors(&self) -> &[Value] {
        &self.0.registry.descriptors
    }

    pub fn select(&self, chat_id: &str, category: &str) -> Result<Value> {
        headless::interactive(chat_id)?;
        ensure!(
            !self.0.closing.load(Ordering::Acquire),
            "tool runtime closed"
        );
        ensure!(!self.0.manager.is_tombstoned(chat_id)?, "tool chat retired");
        self.0.catalog.select(chat_id, category)
    }

    pub fn capsule_target(
        &self,
        chat: &str,
        cwd: &Path,
        namespace: &Value,
    ) -> Result<KernelTarget> {
        headless::interactive(chat)?;
        let mut target = KernelTarget::new(
            chat,
            self.0.manager.generation(chat)?,
            cwd,
            namespace.clone(),
        );
        self.prepare(&mut target.0, "")?;
        Ok(target)
    }

    pub fn prepare(
        &self,
        request: &mut CellRequest,
        category: &str,
    ) -> Result<Arc<dyn InvokeHandler>> {
        Ok(self.prepare_cell(request, category)?.handler)
    }

    pub fn prepare_cell(&self, request: &mut CellRequest, category: &str) -> Result<PreparedCell> {
        headless::interactive(&request.chat_id)?;
        self.prepare_in(request, category, &self.0.catalog, None)
    }

    fn prepare_in(
        &self,
        request: &mut CellRequest,
        category: &str,
        catalog: &Catalog,
        source: Option<&str>,
    ) -> Result<PreparedCell> {
        ensure!(
            !self.0.closing.load(Ordering::Acquire),
            "tool runtime closed"
        );
        ensure!(
            request.cwd.is_absolute() && request.cwd.is_dir(),
            "tool workspace unavailable"
        );
        ensure!(
            self.0.manager.generation(&request.chat_id)? == request.generation,
            "stale kernel generation"
        );
        let limit = fanout::Limit::for_cell(&request.namespace, self.0.fanout)?;
        let mut scope = normalize_scope(&request.namespace["work_scope"])?;
        ensure!(
            scope["chat_id"] == "" || scope["chat_id"] == request.chat_id,
            "tool scope does not own this chat"
        );
        scope["chat_id"] = json!(request.chat_id);
        ensure!(
            scope["kernel_generation"] == 0 || scope["kernel_generation"] == request.generation,
            "tool scope generation mismatch"
        );
        let release = catalog.release_id();
        ensure!(
            scope["catalog_release_id"] == "" || scope["catalog_release_id"] == release,
            "tool scope catalog mismatch"
        );
        scope["kernel_generation"] = json!(request.generation);
        scope["catalog_release_id"] = json!(release);
        let roots = match &request.namespace["workspace_root_ids"] {
            Value::Null => json!([request.cwd]),
            Value::Array(paths) if paths.is_empty() => json!([request.cwd]),
            Value::Array(paths)
                if paths
                    .iter()
                    .all(|p| p.as_str().is_some_and(|s| !s.trim().is_empty())) =>
            {
                json!(paths)
            }
            _ => bail!("invalid workspace root identifiers"),
        };
        let (kind, owner) = if let Some(goal) = scope["goal_id"].as_str().filter(|s| !s.is_empty())
        {
            ("goal", goal)
        } else if let Some(workspace) = scope["workspace_id"].as_str().filter(|s| !s.is_empty()) {
            ("workspace", workspace)
        } else {
            ("chat", request.chat_id.as_str())
        };
        let owner = json!({"kind":kind,"id":owner,"scope":scope});
        let mut mount = catalog.mount(&request.chat_id, category, request.generation)?;
        if let Some(source) = source {
            mount.document["worker"] = json!({"source":source,"restricted":true});
        }
        mount.document["work_scope"] = scope.clone();
        mount.document["workspace_root_ids"] = roots;
        let project_environment = Arc::new(request.namespace["project_environment"].clone());
        request.namespace = mount.document.clone();
        let origin = json!({
            "chat_id":request.chat_id,"run_id":request.run_id, "outer_tool_call_id":request.outer_tool_call_id,
            "cell_execution_id":request.execution_id, "kernel_generation":request.generation.to_string(),
        });
        let context = ToolCall {
            alias: String::new(),
            args: Value::Null,
            chat_id: request.chat_id.clone(),
            run_id: request.run_id.clone(),
            generation: request.generation,
            cwd: request.cwd.clone(),
            origin,
            owner,
            dispatch: mount.dispatch.clone(),
            workspace_revision: scope["workspace_revision"].as_u64().unwrap_or_default(),
            workspace_root_ids: request.namespace["workspace_root_ids"].clone(),
            metadata: Arc::default(),
            route: None,
            overlay_revision: mount.document["session"]["overlay_revision"]
                .as_u64()
                .unwrap_or(0),
        };
        let category_changed = mount.category_changed;
        let grant = Arc::new(Grant {
            host: self.0.clone(),
            context,
            project_environment,
            mount: Arc::new(Mutex::new(mount)),
            terminal: Mutex::default(),
            gate: RwLock::new(()),
            limit,
        });
        Ok(PreparedCell {
            handler: Arc::new(Invocation(grant)),
            category_changed,
        })
    }

    pub fn shutdown(&self) -> Result<()> {
        self.0.closing.store(true, Ordering::Release);
        self.0.execution.shutdown()
    }
}

struct Grant {
    host: Arc<Host>,
    context: ToolCall,
    project_environment: Arc<Value>,
    mount: Arc<Mutex<Mount>>,
    terminal: Mutex<Option<String>>,
    gate: RwLock<()>,
    limit: fanout::Limit,
}

struct Invocation(Arc<Grant>);

impl InvokeHandler for Invocation {
    fn terminal_observation(&self, cell: &CellRequest) -> Option<String> {
        let owner = &self.0.context;
        if owner.chat_id != cell.chat_id
            || owner.run_id != cell.run_id
            || owner.generation != cell.generation
            || owner.origin["cell_execution_id"] != cell.execution_id
            || owner.origin["outer_tool_call_id"] != cell.outer_tool_call_id
            || self.0.host.closing.load(Ordering::Acquire)
        {
            return None;
        }
        self.0.terminal.lock().ok()?.clone()
    }

    fn control_candidate(&self, request: &Value) -> bool {
        request["op"] == "invoke"
            && request["ref_id"] == self.0.context.dispatch["ref_id"]
            && matches!(
                request["args"]["method"].as_str(),
                Some("cancel" | "close" | "resize" | "signal" | "stop" | "write" | "send")
            )
    }

    fn invoke(&self, request: Value, cancel: Cancellation) -> InvokeFuture {
        let grant = self.0.clone();
        Box::pin(async move { grant.invoke(request, cancel).await })
    }
}

fn failure(code: &str, reason: impl ToString, uncertain: bool) -> Value {
    json!({"ok":false,"error":{
        "code":code, "message":reason.to_string().chars().take(1500).collect::<String>(),
        "retryable":false,"may_have_applied":uncertain,
    }})
}

fn read_only(name: &str) -> bool {
    matches!(name, "read_file" | "glob" | "grep")
}

impl Grant {
    fn resolve(&self, request: &Value, nested: &str) -> Result<ToolCall> {
        ensure!(request["args"].is_object(), "arguments must be an object");
        let mount = self
            .mount
            .lock()
            .map_err(|_| anyhow::anyhow!("stale category mount"))?;
        let mut call = self.context.clone();
        call.metadata = Arc::default();
        call.alias = mount.resolve(request)?;
        call.overlay_revision = mount.document["session"]["overlay_revision"]
            .as_u64()
            .unwrap_or(0);
        if call.alias == crate::mutation::contract::MUTATION_HANDLER {
            call.route = Some(mutations::Route::new(request)?);
        }
        if mount.document["worker"]["restricted"] == true && call.alias == "remote_handle_dispatch"
        {
            let allowed = match request["args"]["handle"]["service"].as_str() {
                Some("execution" | "artifacts" | "work") => true,
                Some("context") => {
                    mount.document["worker"]["source"] == "child"
                        && self.host.child_context.as_ref().is_some_and(|catalog| {
                            call.owner["scope"]["catalog_release_id"] == catalog.release_id()
                        })
                }
                _ => false,
            };
            ensure!(allowed, "handle service unavailable in this worker");
        }
        call.dispatch = mount.dispatch.clone();
        call.args = request["args"].clone();
        call.origin["nested_call_id"] = json!(nested);
        Ok(call)
    }

    async fn invoke(self: Arc<Self>, request: Value, cancel: Cancellation) -> Result<Value> {
        if self.host.closing.load(Ordering::Acquire) || cancel.is_cancelled() {
            return Ok(failure("cancelled", "tool admission cancelled", false));
        }
        let _pending = match self.host.track(&self.context.chat_id, &cancel) {
            Ok(tracked) => tracked,
            Err(error) => return Ok(failure("stale_execution_admission", error, false)),
        };
        if request["execution_id"] != self.context.origin["cell_execution_id"]
            || request["outer_tool_call_id"] != self.context.origin["outer_tool_call_id"]
            || request["generation"] != self.context.generation
        {
            return Ok(failure(
                "stale_execution_admission",
                "capability origin mismatch",
                false,
            ));
        }
        let deadline = match request.get("deadline_ms") {
            Some(value) if !value.is_null() => match value.as_u64().filter(|n| *n > 0) {
                None => {
                    return Ok(failure(
                        "invalid_deadline",
                        "deadline_ms must be positive",
                        false,
                    ))
                }
                Some(n) => Some(Duration::from_millis(n)),
            },
            _ => None,
        };
        let operation = self.handle(&request, cancel.clone());
        tokio::pin!(operation);
        if let Some(duration) = deadline {
            tokio::select! {
                result=&mut operation => return result,
                _=tokio::time::sleep(duration) => cancel.cancel(),
            }
        }
        operation.await
    }

    async fn handle(self: &Arc<Self>, request: &Value, cancel: Cancellation) -> Result<Value> {
        let nested = request["request_id"]
            .as_str()
            .context("missing invocation identity")?;
        if request["op"] == "invoke_many" {
            let Some(entries) = request["calls"]
                .as_array()
                .filter(|c| (1..=100).contains(&c.len()))
            else {
                return Ok(failure(
                    "invalid_batch_size",
                    "expected 1–100 read operations",
                    false,
                ));
            };
            let mut calls = Vec::with_capacity(entries.len());
            for (index, entry) in entries.iter().enumerate() {
                match self.resolve(entry, &format!("{nested}:{index}")) {
                    Ok(call) if read_only(&call.alias) => calls.push(call),
                    Ok(_) => {
                        return Ok(failure(
                            "invalid_batch_call",
                            "batch contains a non-read operation",
                            false,
                        ))
                    }
                    Err(e) => return Ok(failure("stale_category_mount", e, false)),
                }
            }
            let width = match self.limit.batch_width(&request["max_concurrency"]) {
                Ok(width) => width,
                Err(e) => return Ok(failure("invalid_concurrency", e, false)),
            };
            let mut pending = JoinSet::new();
            let mut replies = vec![Value::Null; calls.len()];
            let slots = Arc::new(Semaphore::new(width));
            for (index, call) in calls.into_iter().enumerate() {
                let grant = self.clone();
                let signal = cancel.clone();
                let slot = slots.clone().acquire_owned().await?;
                pending.spawn(async move {
                    let _slot = slot;
                    (index, grant.execute(call, signal).await)
                });
            }
            while let Some(answer) = pending.join_next().await {
                let (index, result) = answer?;
                replies[index] = result;
            }
            if let Some(error) = replies.iter().find(|r| r["ok"] != true) {
                return Ok(error.clone());
            }
            let values: Vec<_> = replies
                .into_iter()
                .map(|mut v| v["result"].take())
                .collect();
            return Ok(json!({"ok":true,"results":values}));
        }
        if request["op"] != "invoke"
            || !matches!(
                request["invocation_mode"].as_str().unwrap_or("sync"),
                "sync" | "async"
            )
        {
            return Ok(failure(
                "invalid_invocation_mode",
                "expected sync or async invocation",
                false,
            ));
        }
        let call = match self.resolve(request, nested) {
            Ok(call) => call,
            Err(e) => return Ok(failure("stale_category_mount", e, false)),
        };
        Ok(self.execute(call, cancel).await)
    }

    async fn execute(self: &Arc<Self>, call: ToolCall, cancel: Cancellation) -> Value {
        let (call, control) = if call.alias == "remote_handle_dispatch"
            && !artifact_tools::handles(&call.args)
        {
            let host = self.host.clone();
            let check = spawn_blocking(move || {
                let name = call.args["handle"]["service"].as_str().unwrap_or_default();
                let allowed = match name {
                    "execution" => Self::commands(host.execution.clone(), &call)
                        .is_ok_and(|commands| commands.control_admission(&call.args)),
                    _ => host
                        .registry
                        .remote
                        .get(name)
                        .is_some_and(|(_, control)| control(&call)),
                };
                (call, allowed)
            });
            tokio::select! {
                result=check=>match result {
                    Ok(value)=>value,
                    Err(err)=>return failure("capability_admission_failed",err,false),
                },
                _=cancel.cancelled()=>return failure("cancelled","handle check cancelled",false),
            }
        } else {
            (call, false)
        };
        let _read;
        let _write;
        let _slot;
        if !control {
            if read_only(&call.alias) {
                _read = tokio::select! {
                    lock=self.gate.read()=>lock,
                    _=cancel.cancelled()=>return failure("cancelled","read cancelled in queue",false),
                };
            } else {
                _write = tokio::select! {
                    lock=self.gate.write()=>lock,
                    _=cancel.cancelled()=>return failure("cancelled","call cancelled in queue",false),
                };
            }
            _slot = tokio::select! {
                permit=self.limit.slots.acquire()=>permit,
                _=cancel.cancelled()=>return failure("cancelled","call cancelled before admission",false),
            };
        }
        self.admitted(call, cancel).await
    }

    async fn admitted(self: &Arc<Self>, call: ToolCall, cancel: Cancellation) -> Value {
        if cancel.is_cancelled() || self.host.closing.load(Ordering::Acquire) {
            return failure("cancelled", "tool cancelled before dispatch", false);
        }
        if self.host.mutations.is_some()
            && call.alias != "remote_handle_dispatch"
            && !self
                .mount
                .lock()
                .is_ok_and(|m| m.document["session"]["overlay_revision"] == call.overlay_revision)
        {
            return failure(
                "stale_category_mount",
                "session tools changed while queued",
                false,
            );
        }
        let state = self.host.clone();
        let admitted = call.clone();
        let admission = spawn_blocking(move || state.receipts.admit(&admitted)).await;
        let id = match admission {
            Ok(Ok(id)) => id,
            Ok(Err(err)) => return failure("capability_admission_failed", err, false),
            Err(e) => return failure("capability_admission_failed", e, false),
        };
        let dangerous = !read_only(&call.alias);
        let command = call.alias == "run_command";
        let artifact = artifact_call(&call);
        let mutation = mutations::handles(&call);
        let connector = call.alias == "connectors"
            || call.alias == "remote_handle_dispatch"
                && call.args["handle"]["service"] == "connectors";
        let metadata = call.metadata.clone();
        let result = self.run(call, cancel.clone()).await;
        let (mut reply, meta) = match result {
            Ok(result) => result,
            Err(error) => {
                let code = commands::error_code(&error);
                let code = if is_unknown_effect(&error) {
                    "unknown_effect"
                } else if let Some(code) = crate::goals::error_code(&error) {
                    code
                } else if mutation {
                    crate::mutation::lifecycle::error_code(&error)
                } else if artifact {
                    artifact_tools::error_code(&error)
                } else if connector {
                    crate::connectors::error_code(&error)
                } else if code == "tool_error" {
                    files::error_code(&error)
                } else {
                    code
                };
                let unclear = code == "unknown_effect"
                    || dangerous && code == "receipt_persistence_failed"
                    || command && error.is::<crate::execution::AfterLaunch>();
                let mut reply = failure(code, error, unclear);
                if connector && code == "stale_mcp_handle" {
                    if let Some(message) = metadata
                        .get()
                        .and_then(|meta| crate::connectors::replacement_message(&meta.value))
                    {
                        reply["error"]["message"] = message.into();
                    }
                }
                (reply, json!({}))
            }
        };
        let host = self.host.clone();
        let outcome = spawn_blocking(move || {
            let meta = ReceiptMetadata {
                value: meta,
                terminate: false,
            };
            let mut receipt = host
                .receipts
                .settle(&id, &reply, metadata.get().unwrap_or(&meta))?;
            if (command || mutation) && reply["error"]["may_have_applied"] == true {
                receipt["error"] = json!({"code":reply["error"]["code"],
                    "may_have_applied":true,"retryable":false});
            }
            reply["receipt"] = receipt;
            Ok::<_, anyhow::Error>(reply)
        })
        .await;
        match outcome {
            Ok(Ok(mut reply)) => {
                if reply["receipt"]["terminate"] == true {
                    if cancel.is_cancelled() || self.host.closing.load(Ordering::Acquire) {
                        reply["receipt"]["terminate"] = false.into();
                    } else {
                        let mut terminal = self.terminal.lock().unwrap_or_else(|e| e.into_inner());
                        *terminal = reply["receipt"]["result_metadata"]["terminal_observation"]
                            .as_str()
                            .map(str::to_owned);
                    }
                }
                reply
            }
            Ok(Err(e)) => failure("receipt_persistence_failed", e, dangerous),
            Err(e) => failure("receipt_persistence_failed", e, dangerous),
        }
    }

    fn commands(service: Arc<ExecutionService>, call: &ToolCall) -> Result<Commands> {
        Commands::new(
            service,
            &call.cwd,
            &call.owner,
            &call.origin,
            &call.dispatch,
        )
    }

    async fn run(self: &Arc<Self>, call: ToolCall, cancel: Cancellation) -> Result<(Value, Value)> {
        ensure!(
            !cancel.is_cancelled() && !self.host.closing.load(Ordering::Acquire),
            "call cancelled before dispatch"
        );
        if session::handles(&call) && self.host.registry.artifact_jobs.is_some() {
            let result = self.session_control(call, cancel).await?;
            return Ok((json!({"ok":true,"result":result}), json!({})));
        }
        if mutations::handles(&call) {
            return self.mutation(call, cancel).await;
        }
        if call.alias == "toolbelt" || call.alias == "session" && call.args["operation"] == "status"
        {
            let shared = self.mount.clone();
            let manager = self.host.manager.clone();
            return spawn_blocking(move || {
                let status = if call.alias == "session" {
                    let mut status = manager.session_runtime(&call.chat_id)?;
                    let mut kernel = manager.status(&call.chat_id)?;
                    if let Some(fields) = kernel.as_object_mut() {
                        fields.remove("background_output");
                        fields.remove("latest_checkpoint");
                        fields.remove("latest_recoverable_checkpoint");
                        fields.remove("latest_capsule");
                        fields.remove("latest_auto_restore");
                        fields.remove("legacy_recovery");
                    }
                    ensure!(
                        kernel["generation"] == call.generation,
                        "stale session status"
                    );
                    status["kernel"] = kernel;
                    Some(status)
                } else {
                    None
                };
                let mut mount = shared
                    .lock()
                    .map_err(|_| anyhow::anyhow!("category state unavailable"))?;
                if cancel.is_cancelled() {
                    return Ok((
                        failure("cancelled", "mount cancelled before admission", false),
                        json!({}),
                    ));
                }
                let result = if call.alias == "toolbelt" {
                    mount.toolbelt(&call.args)?
                } else {
                    mount.session_status(
                        &call.args,
                        status.as_ref().context("missing host session status")?,
                    )?
                };
                let mut reply = json!({"ok":true,"result":result});
                if call.alias == "toolbelt" && call.args["operation"] == "mount" {
                    reply["namespace"] = mount.document.clone();
                }
                Ok((reply, json!({})))
            })
            .await?;
        }
        if call.alias == "apply_patch" {
            return self.patch(call, cancel).await;
        }
        let handler = if call.alias == "remote_handle_dispatch" {
            let service = call.args["handle"]["service"]
                .as_str()
                .context("missing handle service")?;
            self.host.registry.remote.get(service).map(|v| &v.0)
        } else if call.alias == "session" {
            self.host.registry.session_handler(&call)?
        } else {
            self.host.registry.handlers.get(&call.alias)
        };
        if let Some(handler) = handler {
            let result = handler(call, cancel).await?;
            return Ok((json!({"ok":true,"result":result}), json!({})));
        }
        let host = self.host.clone();
        let environment = self.project_environment.clone();
        spawn_blocking(move || {
            let cancelled = || cancel.is_cancelled() || host.closing.load(Ordering::Acquire);
            if cancelled() {
                return Ok((
                    failure("cancelled", "operation cancelled before dispatch", false),
                    json!({}),
                ));
            }
            let mut meta = json!({});
            let result = match call.alias.as_str() {
                "read_file" | "glob" | "grep" => {
                    let files = Files::new(&call.cwd, host.artifacts.clone(), &call.chat_id)?
                        .with_journal_root(&host.journal)?;
                    let mut value = match call.alias.as_str() {
                        "read_file" => files.read_file_cancellable(&call.args, &cancelled)?,
                        "glob" => files.glob_cancellable(&call.args, &cancelled)?,
                        _ => files.grep_cancellable(&call.args, &cancelled)?,
                    };
                    meta = value["receipt_metadata"].take();
                    value["result"].take()
                }
                _ if artifact_call(&call) => {
                    let service = ArtifactTools::new(
                        host.artifacts.clone(),
                        &call.cwd,
                        &call.chat_id,
                        &call.origin,
                        &call.dispatch,
                    )?;
                    let service = if let Some(work) = &host.registry.artifact_work {
                        service.with_work(&call.owner["scope"], work.clone())?
                    } else {
                        service
                    };
                    let service = if let Some(enqueue) = &host.registry.artifact_jobs {
                        service.with_jobs(enqueue.clone())
                    } else {
                        service
                    };
                    let result = if call.alias == "artifacts" {
                        service.invoke(&call.args, &cancelled)?
                    } else {
                        service.dispatch(&call.args, &cancelled)?
                    };
                    if result["schema"] == "variant1.artifact-save-result.v1"
                        && result["verified"] == true
                    {
                        meta = changes::saved_artifact(&call, &result);
                    }
                    result
                }
                "run_command" | "remote_handle_dispatch"
                    if call.alias == "run_command"
                        || call.args["handle"]["service"] == "execution" =>
                {
                    let commands = Self::commands(host.execution.clone(), &call)?
                        .with_project_environment(&environment)?;
                    if call.alias == "run_command" {
                        let mut observed = Value::Null;
                        let result = commands.run_observed(&call.args, &cancelled, &mut observed);
                        if observed.is_object() {
                            call.set_receipt_metadata(observed)?;
                        }
                        result?
                    } else {
                        commands.dispatch(&call.args, &cancelled)?
                    }
                }
                _ => bail!("capability unavailable in this host"),
            };
            Ok((json!({"ok":true,"result":result}), meta))
        })
        .await?
    }
}

fn artifact_call(call: &ToolCall) -> bool {
    call.alias == "artifacts"
        || call.alias == "remote_handle_dispatch" && artifact_tools::handles(&call.args)
}

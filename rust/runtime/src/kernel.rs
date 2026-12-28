pub mod capsules;
pub(crate) mod changes;
mod continuity;
pub use continuity::KernelTarget;
#[cfg(target_os = "macos")]
mod fonts;
mod jobs;
pub use jobs::KERNEL_JOBS;
mod ledger;
mod legacy;
pub(crate) use legacy::catalog_runtime;
pub use legacy::legacy_runtime;
mod notebook;
mod notebook_context;
mod resources;
mod tombstone;
mod worker;
pub(crate) use worker::scratch::{Generation as ScratchDirectory, Scratch as ScratchRoot};

use crate::bridge::{Cancellation, InvokeHandler};
use crate::output::{Output, OutputLimits};
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ledger::Ledger;
pub use resources::KernelPin;
use resources::{Monitor, QueueEntry};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch, Mutex as AsyncMutex, RwLock, Semaphore};
use tokio::time::{timeout, Instant};
pub use variant1_execution_hosts::JobLimits;
use variant1_kernel_supervisor::bridge::canonicalize;
use worker::Worker;

const PROTOCOL: &str = "variant1.repl-protocol.v1";
const EXECUTION_CONTROL: &str = "variant1.kernel-execution-control.v1";

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("kernel entropy unavailable: {e}"))?;
    Ok(bytes)
}

fn unique() -> Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(random::<18>()?))
}

fn digest(value: &Value) -> Result<String> {
    let mut canonical = value.clone();
    canonicalize(&mut canonical)?;
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&canonical)?)
    ))
}

#[derive(Clone, Debug)]
pub struct KernelConfig {
    pub command: Vec<String>,
    pub root: PathBuf,
    pub instance_id: String,
    pub profile: String,
    pub boot_timeout: Duration,
    pub cell_timeout: Duration,
    pub stop_new_kernels: bool,
    pub checkpoint_enabled: bool,
    pub restore_on_boot: bool,
    pub checkpoint_reasons: Option<Vec<String>>,
    pub worker_stream_chunk_bytes: usize,
    pub worker_stream_cell_bytes: usize,
    pub worker_rich_message_bytes: usize,
    pub bridge_timeout: Duration,
    pub interrupt_grace: Duration,
    pub shutdown_grace: Duration,
    pub max_bridge_bytes: usize,
    pub max_boot_concurrency: usize,
    pub max_live_kernels: usize,
    pub fanout: usize,
    pub output: OutputLimits,
    pub job_limits: JobLimits,
    pub idle_lifetime: Duration,
    pub absolute_lifetime: Duration,
}

impl KernelConfig {
    fn settings() -> Self {
        Self {
            command: Vec::new(),
            root: PathBuf::new(),
            instance_id: String::new(),
            profile: "core.v1".to_owned(),
            boot_timeout: Duration::from_secs(30),
            cell_timeout: Duration::ZERO,
            stop_new_kernels: false,
            checkpoint_enabled: false,
            restore_on_boot: false,
            checkpoint_reasons: None,
            worker_stream_chunk_bytes: 64 * 1024,
            worker_stream_cell_bytes: 16 * 1024 * 1024,
            worker_rich_message_bytes: 8 * 1024 * 1024,
            bridge_timeout: Duration::from_secs(120),
            interrupt_grace: Duration::from_secs(2),
            shutdown_grace: Duration::from_secs(3),
            max_bridge_bytes: 1024 * 1024,
            max_boot_concurrency: 2,
            max_live_kernels: 0,
            fanout: 8,
            output: OutputLimits::default(),
            job_limits: JobLimits::default(),
            idle_lifetime: Duration::ZERO,
            absolute_lifetime: Duration::ZERO,
        }
    }

    pub fn check_settings(apply: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        let mut config = Self::settings();
        apply(&mut config)?;
        config.validate_limits()
    }

    fn validate_limits(&self) -> Result<()> {
        worker::profile(&self.profile)?;
        ensure!(
            self.worker_stream_chunk_bytes > 0
                && self.worker_stream_cell_bytes > 0
                && self.worker_rich_message_bytes > 0,
            "invalid worker output limits"
        );
        ensure!(
            (1..=64).contains(&self.fanout)
                && (1024..=u32::MAX as usize).contains(&self.max_bridge_bytes),
            "invalid bridge limits"
        );
        ensure!(
            self.max_boot_concurrency > 0
                && self.max_boot_concurrency <= Semaphore::MAX_PERMITS
                && self.max_live_kernels <= Semaphore::MAX_PERMITS,
            "invalid kernel concurrency limit"
        );
        Ok(())
    }

    pub fn source(app_root: &Path, runtime_root: &Path, instance_id: &str) -> Result<Self> {
        let worker_root = app_root.join("worker");
        let python = worker_root.join(if cfg!(windows) {
            ".venv/Scripts/python.exe"
        } else {
            ".venv/bin/python"
        });
        let main = worker_root.join("kernel_runtime/worker_main.py");
        ensure!(main.is_file(), "CPython worker entry point missing");
        let mut config = Self::packaged(&python, runtime_root, instance_id)?;
        config
            .command
            .push(main.to_str().context("invalid worker path")?.to_owned());
        Ok(config)
    }

    pub fn packaged(worker: &Path, runtime_root: &Path, instance_id: &str) -> Result<Self> {
        ensure!(
            worker.is_absolute() && worker.is_file(),
            "configured CPython worker missing"
        );
        Ok(Self {
            command: vec![worker
                .to_str()
                .context("invalid worker executable")?
                .to_owned()],
            root: runtime_root.join("data/astb"),
            instance_id: instance_id.to_owned(),
            ..Self::settings()
        })
    }
}

#[derive(Clone)]
pub struct CellRequest {
    pub chat_id: String,
    pub run_id: String,
    pub outer_tool_call_id: String,
    pub execution_id: String,
    pub generation: u64,
    pub cwd: PathBuf,
    pub namespace: Value,
    pub code: String,
    pub timeout: Option<Duration>,
}

impl CellRequest {
    fn workspace(&self) -> Result<Value> {
        Self::workspace_binding(&self.cwd, &self.namespace)
    }

    fn workspace_binding(cwd: &Path, namespace: &Value) -> Result<Value> {
        let scope = crate::execution_store::normalize_scope(&namespace["work_scope"])?;
        let roots = match &namespace["workspace_root_ids"] {
            Value::Array(ids) if !ids.is_empty() => ids
                .iter()
                .map(|v| {
                    v.as_str()
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned)
                        .context("invalid workspace root")
                })
                .collect::<Result<Vec<_>>>()?,
            Value::Array(_) | Value::Null => {
                vec![cwd.to_str().context("invalid workspace path")?.to_owned()]
            }
            _ => bail!("invalid workspace roots"),
        };
        let normalized: Vec<_> = roots
            .iter()
            .map(|p| {
                if cfg!(windows) {
                    p.replace('/', "\\").to_lowercase()
                } else {
                    p.clone()
                }
            })
            .collect();
        let fingerprint = digest(
            &json!({"schema":"variant1.kernel-workspace-binding.v1","roots":normalized,"revision":scope["workspace_revision"]}),
        )?;
        Ok(
            json!({"workspace_fingerprint":fingerprint,"workspace_root":cwd,"workspace_roots":roots,"workspace_revision":scope["workspace_revision"]}),
        )
    }

    fn control_binding(&self) -> Result<String> {
        ensure!(
            self.cwd.is_absolute() && self.cwd.is_dir(),
            "workspace is unavailable"
        );
        ensure!(
            self.namespace["capabilities"].is_array(),
            "capability list missing"
        );
        ensure!(
            self.generation > 0 && self.generation < i64::MAX as u64,
            "invalid kernel generation"
        );
        let scope = crate::execution_store::normalize_scope(&self.namespace["work_scope"])?;
        ensure!(
            scope["chat_id"] == "" || scope["chat_id"] == self.chat_id,
            "cell workspace scope mismatch"
        );
        ensure!(
            scope["kernel_generation"] == 0 || scope["kernel_generation"] == self.generation,
            "stale kernel generation"
        );
        digest(&json!({
            "cwd":self.cwd, "workspace":self.workspace()?["workspace_fingerprint"],
            "catalog":self.namespace["catalog_release_id"],
            "profile":self.namespace["session"]["profile_id"],
            "environment":self.namespace["session"]["environment_digest"],
        }))
    }

    fn binding(&self) -> Result<String> {
        ensure!(
            !self.run_id.trim().is_empty() && !self.outer_tool_call_id.trim().is_empty(),
            "missing cell origin"
        );
        ensure!(
            (1..=160).contains(&self.execution_id.len())
                && self
                    .execution_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b)),
            "invalid cell identity"
        );
        self.control_binding()
    }
}

#[derive(Clone, Debug)]
pub struct CellResult {
    pub status: String,
    pub execution_id: String,
    pub chat_id: String,
    pub generation: u64,
    pub pid: u32,
    pub text: String,
    pub terminal: Value,
    pub retired: bool,
    conclusion: Option<String>,
    details: Value,
}

impl CellResult {
    pub fn conclusion(&self, chat: &str, execution: &str) -> Option<&str> {
        self.conclusion.as_deref().filter(|_| {
            self.chat_id == chat
                && self.execution_id == execution
                && self.status == "ok"
                && !self.retired
                && self.details["terminate"] == true
                && self.details["ledger"]["error"].is_null()
        })
    }

    pub fn to_dict(&self) -> Value {
        let mut document = self.details.clone();
        document["schema"] = json!("variant1.kernel-execution.v1");
        document["status"] = json!(self.status);
        document["execution_id"] = json!(self.execution_id);
        document["chat_id"] = json!(self.chat_id);
        document["kernel_generation"] = json!(self.generation);
        document["text"] = json!(self.text);
        document["hard_restarted"] = json!(self.retired);
        document
    }
}

struct Session {
    generation: u64,
    tombstone: Cancellation,
    worker: Arc<AsyncMutex<Option<Worker>>>,
    pid: Option<u32>,
    monitor: Option<Arc<Monitor>>,
    waiters: Arc<std::sync::atomic::AtomicUsize>,
    pins: Arc<std::sync::atomic::AtomicUsize>,
    last_exit: Value,
    interrupt: Option<(String, watch::Sender<u8>)>,
}

impl Session {
    fn advance(&mut self, reason: &str) {
        self.last_exit =
            json!({"reason":reason,"at":resources::now(),"generation":self.generation});
        self.generation += 1;
        self.pid = None;
        self.monitor = None;
    }
}

#[derive(Default)]
struct Registry {
    sessions: HashMap<String, Session>,
    ledger: Option<Arc<Ledger>>,
}

struct Core {
    config: KernelConfig,
    new_kernel_allowed: AtomicBool,
    registry: Mutex<Registry>,
    boots: Semaphore,
    capacity: AsyncMutex<()>,
    live: Option<Arc<Semaphore>>,
    stop: watch::Sender<bool>,
    active: RwLock<()>,
}

#[derive(Clone)]
pub struct KernelManager(Arc<Core>);

struct Stop {
    user: watch::Receiver<bool>,
    tombstone: Cancellation,
    shutdown: watch::Receiver<bool>,
    dropped: oneshot::Receiver<()>,
    interrupt: watch::Receiver<u8>,
}

impl Stop {
    fn requested(&mut self) -> bool {
        *self.interrupt.borrow() != 0 || self.hard()
    }

    fn hard(&mut self) -> bool {
        *self.interrupt.borrow() == 2
            || self.tombstone.is_cancelled()
            || *self.user.borrow()
            || *self.shutdown.borrow()
            || self
                .dropped
                .try_recv()
                .is_err_and(|e| e == oneshot::error::TryRecvError::Closed)
    }

    async fn wait(&mut self) {
        self.wait_for(1).await
    }

    async fn wait_for(&mut self, level: u8) {
        if self.hard() || *self.interrupt.borrow() >= level {
            return;
        }
        async fn raised(signal: &mut watch::Receiver<bool>) {
            if signal.wait_for(|value| *value).await.is_err() {
                std::future::pending::<()>().await;
            }
        }
        tokio::select! {
            _ = self.interrupt.wait_for(|v| *v >= level) => (),
            _ = self.tombstone.cancelled() => (),
            _ = raised(&mut self.user) => (),
            _ = raised(&mut self.shutdown) => (),
            _ = &mut self.dropped => (),
        }
    }
}

impl KernelManager {
    pub fn open(config: KernelConfig) -> Result<Self> {
        ensure!(
            config
                .command
                .first()
                .is_some_and(|path| Path::new(path).is_absolute()),
            "missing worker executable"
        );
        config.validate_limits()?;
        let registry = Registry {
            ledger: Some(Arc::new(Ledger::open(&config)?)),
            ..Default::default()
        };
        Ok(Self(Arc::new(Core {
            boots: Semaphore::new(config.max_boot_concurrency),
            capacity: AsyncMutex::new(()),
            live: (config.max_live_kernels > 0)
                .then(|| Arc::new(Semaphore::new(config.max_live_kernels))),
            new_kernel_allowed: AtomicBool::new(!config.stop_new_kernels),
            config,
            registry: Mutex::new(registry),
            stop: watch::channel(false).0,
            active: RwLock::new(()),
        })))
    }

    pub fn set_new_kernel_allowed(&self, allowed: bool) {
        self.0.new_kernel_allowed.store(allowed, Ordering::Release);
    }

    fn allow_boot(&self) -> Result<()> {
        ensure!(
            self.0.new_kernel_allowed.load(Ordering::Acquire),
            "new_kernels_stopped"
        );
        Ok(())
    }

    fn registry(&self) -> Result<MutexGuard<'_, Registry>> {
        self.0
            .registry
            .lock()
            .map_err(|_| anyhow::anyhow!("kernel registry unavailable"))
    }

    fn ledger(&self) -> Result<Arc<Ledger>> {
        self.registry()?
            .ledger
            .clone()
            .context("kernel storage closed")
    }

    pub(crate) fn owns(&self, root: &Path, instance: &str) -> bool {
        self.0.config.instance_id == instance && self.owns_root(root)
    }

    pub(crate) fn owns_root(&self, astb: &Path) -> bool {
        self.0.config.root == astb && !*self.0.stop.borrow()
    }

    pub fn session_runtime(&self, chat: &str) -> Result<Value> {
        ensure!(!*self.0.stop.borrow(), "kernel manager is closing");
        let ledger = self.ledger()?;
        ledger.check_open(chat)?;
        legacy::session_runtime(&ledger.root, chat)
    }

    pub(crate) fn fanout(&self) -> usize {
        self.0.config.fanout
    }

    pub fn artifacts(&self) -> Result<Arc<crate::artifacts::ArtifactStore>> {
        Ok(self
            .registry()?
            .ledger
            .as_ref()
            .context("kernel storage closed")?
            .artifacts
            .clone())
    }

    pub fn generation(&self, chat_id: &str) -> Result<u64> {
        ensure!(
            !chat_id.trim().is_empty() && chat_id.trim() == chat_id,
            "invalid kernel chat"
        );
        let mut registry = self.registry()?;
        ensure!(!*self.0.stop.borrow(), "kernel manager is closing");
        if let Some(slot) = registry.sessions.get_mut(chat_id) {
            ensure!(!slot.tombstone.is_cancelled(), "kernel chat tombstoned");
            let owned = slot.worker.clone();
            if let Ok(mut guard) = owned.try_lock() {
                if guard.as_ref().is_some_and(|w| !w.live()) {
                    guard.take();
                    slot.advance("worker_exited");
                }
            }
            return Ok(slot.generation);
        }
        let generation = registry
            .ledger
            .as_ref()
            .context("kernel storage closed")?
            .next_generation(chat_id)?;
        registry.sessions.insert(
            chat_id.to_owned(),
            Session {
                generation,
                tombstone: Cancellation::default(),
                interrupt: None,
                worker: Arc::new(AsyncMutex::new(None)),
                pid: None,
                monitor: None,
                waiters: Arc::default(),
                pins: Arc::default(),
                last_exit: Value::Null,
            },
        );
        Ok(generation)
    }

    fn advance(&self, request: &CellRequest) -> Result<()> {
        let mut registry = self.registry()?;
        let session = registry
            .sessions
            .get_mut(&request.chat_id)
            .context("missing kernel chat")?;
        ensure!(
            session.generation == request.generation,
            "kernel generation shifted"
        );
        session.advance("worker_retired");
        Ok(())
    }

    pub async fn execute(
        &self,
        request: CellRequest,
        handler: Arc<dyn InvokeHandler>,
        cancel: watch::Receiver<bool>,
        progress: mpsc::Sender<Value>,
    ) -> Result<CellResult> {
        let manager = self.clone();
        let (_lifetime, dropped) = oneshot::channel();
        let (_interrupt, receive) = watch::channel(0);
        let stop = Stop {
            user: cancel,
            tombstone: Cancellation::default(),
            shutdown: self.0.stop.subscribe(),
            dropped,
            interrupt: receive,
        };
        tokio::spawn(async move { manager.drive(request, handler, stop, progress).await }).await?
    }

    async fn launch(
        &self,
        ledger: &Arc<Ledger>,
        request: &CellRequest,
        binding: String,
        mut stop: Option<&mut Stop>,
        approval: Option<&continuity::Approval>,
    ) -> Result<Worker> {
        async fn wait(stop: &mut Option<&mut Stop>, tombstone: &Cancellation) {
            match stop {
                Some(stop) => stop.wait().await,
                None => tombstone.cancelled().await,
            }
        }
        let config = &self.0.config;
        let tombstone = self
            .registry()?
            .sessions
            .get(&request.chat_id)
            .context("missing kernel chat")?
            .tombstone
            .clone();
        let _boot = tokio::select! {
            biased;
            _ = wait(&mut stop,&tombstone) => bail!("cell cancelled before boot"),
            permit = self.0.boots.acquire() => permit?,
        };
        self.allow_boot()?;
        if let Some(approval) = approval {
            approval.check()?;
        }
        ledger.scratch.check()?;
        let permit = self.reserve_capacity().await?;
        self.allow_boot()?;
        ensure!(
            !*self.0.stop.borrow() && !stop.as_deref_mut().is_some_and(Stop::requested),
            "cell cancelled while reserving a kernel slot"
        );
        if let Some(approval) = approval {
            approval.check()?;
        }
        let directory = ledger.scratch.generation()?;
        ledger.begin_generation(&request.chat_id, request.generation)?;
        let started = Instant::now();
        let launch = timeout(
            config.boot_timeout,
            Worker::start(config, request, binding, directory),
        )
        .await
        .context("kernel boot deadline expired")
        .and_then(|r| r);
        let (mut worker, nonce) = match launch {
            Ok(worker) => worker,
            Err(error) => {
                self.advance(request)?;
                return Err(error);
            }
        };
        worker.permit = permit;
        let remaining = config.boot_timeout.saturating_sub(started.elapsed());
        let ready = tokio::select! {
            biased;
            _ = wait(&mut stop,&tombstone) => Err(anyhow::anyhow!("cell cancelled during boot")),
            result = timeout(remaining,worker.ready(request.generation,&nonce)) =>
                result.context("kernel boot deadline expired").and_then(|r|r),
        };
        if let Err(error) = ready {
            self.advance(request)?;
            worker.quiesce().await?;
            return Err(error);
        }
        if stop.is_some() {
            if let Err(error) = worker.auto_restore(ledger).await {
                self.advance(request)?;
                worker.close(false, config.shutdown_grace).await?;
                return Err(error);
            }
        }
        let mut registry = self.registry()?;
        let session = registry
            .sessions
            .get_mut(&request.chat_id)
            .context("missing kernel chat")?;
        session.pid = Some(worker.pid);
        session.monitor = Some(worker.monitor.clone());
        Ok(worker)
    }

    async fn drive(
        &self,
        request: CellRequest,
        handler: Arc<dyn InvokeHandler>,
        mut stop: Stop,
        progress: mpsc::Sender<Value>,
    ) -> Result<CellResult> {
        let _active = self.0.active.read().await;
        ensure!(!stop.requested(), "cell cancelled before admission");
        let binding = request.binding()?;
        ensure!(
            self.generation(&request.chat_id)? == request.generation,
            "stale kernel generation"
        );
        let (worker, ledger, queued) = {
            let registry = self.registry()?;
            let session = registry
                .sessions
                .get(&request.chat_id)
                .context("kernel chat missing")?;
            stop.tombstone = session.tombstone.clone();
            (
                session.worker.clone(),
                registry
                    .ledger
                    .as_ref()
                    .context("kernel storage closed")?
                    .clone(),
                QueueEntry::new(&session.waiters),
            )
        };
        let mut slot = tokio::select! {
            biased;
            _ = stop.wait() => bail!("cell cancelled while queued"),
            slot = worker.lock() => slot,
        };
        drop(queued);
        ensure!(
            self.generation(&request.chat_id)? == request.generation,
            "stale kernel generation"
        );
        let config = &self.0.config;
        if let Some(live) = slot.as_ref() {
            if !live.live() {
                let failed = slot.take().unwrap();
                self.advance(&request)?;
                failed.close(false, config.shutdown_grace).await?;
                bail!("worker exited before cell dispatch");
            }
            ensure!(
                binding == live.binding,
                "kernel is pinned to a different workspace or profile"
            );
        } else {
            ledger.preflight(&request)?;
            *slot = Some(
                self.launch(&ledger, &request, binding, Some(&mut stop), None)
                    .await?,
            );
        }
        ensure!(!stop.requested(), "cell cancelled before admission");
        let active = slot.as_mut().context("worker absent after boot")?;
        active.check_scratch()?;
        let (request, admission) = {
            let store = ledger.clone();
            tokio::task::spawn_blocking(move || {
                let admission = store.admit(&request)?;
                Ok::<_, anyhow::Error>((request, admission))
            })
            .await??
        };
        let mut output =
            Output::with_limits(ledger.artifacts.clone(), &request.chat_id, config.output);
        let start = Instant::now();
        let pid = active.pid;
        let profile = active.profile.clone();
        let monitor = active.monitor.clone();
        monitor.begin(&request);
        let (interrupt, receive) = watch::channel(0);
        stop.interrupt = receive;
        self.registry()?
            .sessions
            .get_mut(&request.chat_id)
            .context("missing kernel chat")?
            .interrupt = Some((request.execution_id.clone(), interrupt));
        let mut conclusion = None;
        let cell = Cell {
            request: &request,
            stop: &mut stop,
            output: &mut output,
            conclusion: &mut conclusion,
            progress: &progress,
            config,
            dropped: 0,
            prepared: false,
            submitted: false,
            intent: None,
        };
        let mut outcome = cell.run(active, handler).await;
        self.registry()?
            .sessions
            .get_mut(&request.chat_id)
            .context("missing kernel chat")?
            .interrupt
            .take();
        let reply_status = outcome.settle_intent(stop.requested());
        let settled = active
            .finish(&request.execution_id, config.interrupt_grace)
            .await;
        if !settled || !active.live() {
            outcome.retired = true;
        }
        if outcome.retired && !stop.tombstone.is_cancelled() {
            let worker = slot.take().unwrap();
            self.advance(&request)?;
            if let Err(e) = worker.close(false, config.shutdown_grace).await {
                outcome.terminal["cleanup_error"] = json!(e.to_string());
            }
        }
        let conclusion = conclusion.filter(|_| {
            outcome.terminal["status"] == "ok" && !outcome.retired && !stop.requested()
        });
        if let Some(observation) = &conclusion {
            output.push(&json!({"type":"execution_control","content":{
                "schema":EXECUTION_CONTROL,"terminate":true,"observation":observation
            }}))?;
        }
        let mut details = output.projection();
        monitor.finish(
            &request.execution_id,
            &mut details,
            output.artifact_bytes(),
            &config.output,
        );
        let status = outcome.terminal["status"]
            .as_str()
            .unwrap_or("unknown_effect")
            .to_owned();
        details["execution_count"] = json!(outcome.terminal["execution_count"]
            .as_u64()
            .unwrap_or_default());
        details["reply_status"] = json!(reply_status);
        details["runtime_profile"] = profile;
        details["duration_ms"] = json!(start.elapsed().as_secs_f64() * 1000.0);
        details["dropped_progress"] = json!(outcome.dropped);
        details["error"] = if status == "ok" {
            Value::Null
        } else {
            let error = &outcome.terminal["error"];
            json!({
                "code":error["code"].as_str().or(error["name"].as_str()).unwrap_or("kernel_execution_error"),
                "message":error["message"].as_str().unwrap_or(output.error_value()),
            })
        };
        let result = CellResult {
            pid,
            status,
            details,
            terminal: outcome.terminal,
            retired: outcome.retired,
            conclusion,
            execution_id: request.execution_id,
            chat_id: request.chat_id,
            generation: request.generation,
            text: output.text(),
        };
        let settle = move || ledger.settle(admission, result, output.evidence());
        Ok(tokio::task::spawn_blocking(settle).await?)
    }

    pub async fn retire(&self, chat_id: &str, generation: u64) -> Result<()> {
        let _active = self.0.active.read().await;
        let owned = self
            .registry()?
            .sessions
            .get(chat_id)
            .context("kernel not found")?
            .worker
            .clone();
        let mut slot = owned.lock().await;
        {
            let mut registry = self.registry()?;
            let session = registry
                .sessions
                .get_mut(chat_id)
                .context("kernel not found")?;
            ensure!(!session.tombstone.is_cancelled(), "kernel chat tombstoned");
            ensure!(session.generation == generation, "stale kernel generation");
            if slot.is_some() {
                session.advance("retired");
            }
        }
        if let Some(worker) = slot.take() {
            worker
                .retire_with_checkpoint(
                    &self.ledger()?,
                    "workspace_rebound",
                    self.0.config.shutdown_grace,
                )
                .await?;
        }
        Ok(())
    }

    pub async fn shutdown(&self) -> Result<()> {
        self.0.stop.send_replace(true);
        let _active = self.0.active.write().await;
        let sessions = std::mem::take(&mut self.registry()?.sessions);
        let mut tasks = tokio::task::JoinSet::new();
        for session in sessions.into_values() {
            let grace = self.0.config.shutdown_grace;
            let ledger = self.ledger()?;
            tasks.spawn(async move {
                if let Some(mut worker) = session.worker.lock().await.take() {
                    if session.tombstone.is_cancelled() {
                        return worker.quiesce().await;
                    }
                    worker
                        .retire_with_checkpoint(&ledger, "backend_shutdown", grace)
                        .await?;
                }
                Ok::<(), anyhow::Error>(())
            });
        }
        let mut errors = Vec::new();
        while let Some(task) = tasks.join_next().await {
            if let Err(error) = task.map_err(anyhow::Error::from).and_then(|r| r) {
                errors.push(error.to_string());
            }
        }
        self.registry()?.ledger.take();
        ensure!(
            errors.is_empty(),
            "kernel cleanup failed: {}",
            errors.join(", ")
        );
        Ok(())
    }
}

struct Cell<'a> {
    request: &'a CellRequest,
    stop: &'a mut Stop,
    output: &'a mut Output,
    conclusion: &'a mut Option<String>,
    progress: &'a mpsc::Sender<Value>,
    config: &'a KernelConfig,
    dropped: usize,
    prepared: bool,
    submitted: bool,
    intent: Option<Intent>,
}

#[derive(Clone, Copy, PartialEq)]
enum Intent {
    Cancel,
    Timeout,
}

struct Outcome {
    terminal: Value,
    retired: bool,
    dropped: usize,
    intent: Option<Intent>,
}

impl Outcome {
    fn settle_intent(&mut self, stopped: bool) -> String {
        if self.terminal["type"] != "done" {
            return String::new();
        }
        let reply = self.terminal["status"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if self.intent == Some(Intent::Timeout) {
            self.terminal["status"] = json!("timeout");
            self.terminal["error"] = json!({"code":"kernel_timeout",
                "message":"Cell execution timed out. Partial effects may already exist."});
        } else if stopped || self.intent == Some(Intent::Cancel) || reply == "cancelled" {
            self.terminal["status"] = json!("cancelled");
            self.terminal["error"] = json!({"code":"kernel_cell_cancelled",
                "message":"Cell cancelled by the host. Partial effects may already exist."});
        }
        reply
    }
}

impl Cell<'_> {
    async fn run(mut self, worker: &mut Worker, handler: Arc<dyn InvokeHandler>) -> Outcome {
        match self.dispatch(worker, handler).await {
            Ok(terminal) => Outcome {
                terminal,
                retired: false,
                dropped: self.dropped,
                intent: self.intent,
            },
            Err(error) => {
                let (status, code) = if self.submitted {
                    ("unknown_effect", "kernel_execution_unconfirmed")
                } else if self.intent == Some(Intent::Timeout) {
                    ("timeout", "kernel_timeout")
                } else if self.stop.requested() {
                    ("cancelled", "kernel_cell_cancelled")
                } else {
                    ("error", "kernel_cell_not_submitted")
                };
                Outcome {
                    terminal: json!({"status":status,"error":{"code":code, "message":error.to_string()}}),
                    retired: self.submitted || !self.prepared,
                    dropped: self.dropped,
                    intent: None,
                }
            }
        }
    }

    async fn interrupt(
        &mut self,
        worker: &Worker,
        deadline: Option<Instant>,
    ) -> Result<Option<Instant>> {
        let id = &self.request.execution_id;
        let steering = self.intent == Some(Intent::Cancel) && !self.stop.hard();
        let now = Instant::now();
        let until = deadline
            .unwrap_or(now)
            .min(now)
            .checked_add(self.config.interrupt_grace)
            .context("worker interrupt deadline out of range")?;
        worker.bridge.forget_execution(id).await;
        let interrupt = format!("interrupt-{}", unique()?);
        tokio::time::timeout_at(
            until,
            worker.send(&interrupt, "interrupt", json!({"target_id":id})),
        )
        .await
        .context("worker interrupt deadline expired")??;
        let remaining = until.saturating_duration_since(Instant::now());
        tokio::select! {
            biased;
            _ = self.stop.wait_for(2), if steering => return Ok(None),
            _ = due(deadline), if steering => return Ok(None),
            settled = worker.finish(id, remaining) => {
                ensure!(settled, "nested operation cancellation unsettled");
            }
        }
        Ok((!steering).then_some(until))
    }

    async fn dispatch(
        &mut self,
        worker: &mut Worker,
        handler: Arc<dyn InvokeHandler>,
    ) -> Result<Value> {
        let request = self.request;
        let id = &request.execution_id;
        tokio::select! {
            biased;
            _ = self.stop.wait() => bail!("cell cancelled before namespace synchronization"),
            result = timeout(self.config.boot_timeout,worker.prepare(request,handler.clone())) => {
                result.context("namespace synchronization deadline expired")??;
            }
        }
        self.prepared = true;
        ensure!(!self.stop.requested(), "cell cancelled before dispatch");
        let fields = json!({
            "code":request.code, "admission":{
                "schema":"variant1.kernel-execution-admission.v1","execution_id":id,
                "outer_tool_call_id":request.outer_tool_call_id, "chat_id":request.chat_id,
                "generation":request.generation,
            }
        });
        let deadline = [request.timeout, Some(self.config.cell_timeout)]
            .into_iter()
            .flatten()
            .filter(|d| !d.is_zero())
            .min()
            .map(|d| {
                Instant::now()
                    .checked_add(d)
                    .context("cell deadline out of range")
            })
            .transpose()?;
        tokio::select! {
            biased;
            _=self.stop.wait() => bail!("cancelled during cell delivery"),
            _=due(deadline) => {
                self.intent = Some(Intent::Timeout);
                bail!("timed out during cell delivery")
            },
            result=timeout(self.config.boot_timeout,worker.send_tracked(id,"execute",fields, &mut self.submitted)) => {
                result.context("cell delivery deadline expired")??;
            }
        }
        let mut grace_end = None;
        loop {
            let level = if self.intent.is_some() { 2 } else { 1 };
            let event = tokio::select! {
                biased;
                _ = self.stop.wait_for(level), if grace_end.is_none() => {
                    self.intent = Some(Intent::Cancel);
                    None
                },
                _ = due(grace_end.or(deadline)) => {
                    ensure!(grace_end.is_none(), "worker did not confirm interruption");
                    self.intent = Some(Intent::Timeout);
                    None
                }
                event = worker.receive() => Some(event?),
            };
            let Some(mut event) = event else {
                grace_end = self.interrupt(worker, deadline).await?;
                continue;
            };
            if event["id"] != *id {
                if !event["id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("interrupt-"))
                {
                    self.output.stale();
                }
                continue;
            }
            if event["type"] == "execution_control" {
                let control = &event["content"];
                *self.conclusion = handler.terminal_observation(request).filter(|text| {
                    control["schema"] == EXECUTION_CONTROL
                        && control["terminate"] == true
                        && control["observation"].as_str() == Some(text.as_str())
                });
                continue;
            }
            if let Some(fields) = event.as_object_mut() {
                fields.remove("terminate");
            }
            if self.progress.try_send(event.clone()).is_err() {
                self.dropped += 1;
            }
            if event["type"] == "done" {
                return Ok(event);
            }
            self.output.push(&event)?;
        }
    }
}

async fn due(deadline: Option<Instant>) {
    if let Some(instant) = deadline {
        tokio::time::sleep_until(instant).await;
    } else {
        std::future::pending::<()>().await;
    }
}

mod control;
pub(crate) use control::CatalogEdit;

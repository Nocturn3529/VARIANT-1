use crate::execution_store::{new_execution_id, ExecutionStore, Transition};
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};
use variant1_execution_hosts::{Process, SpawnSpec, Stream, Transport};

mod actions;
mod bounded;
mod input;
mod plan;
#[cfg(test)]
mod pty_tests;
mod watcher;
use input::Input;
use plan::Plan;

const MAX_INPUT: usize = 1024 * 1024;

#[derive(Debug)]
pub(crate) struct AfterLaunch(String);

impl std::fmt::Display for AfterLaunch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

pub(crate) fn after_launch(error: anyhow::Error) -> anyhow::Error {
    let marker = AfterLaunch(error.to_string());
    error.context(marker)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

fn flag(args: &Value, name: &str, default: bool) -> Result<bool> {
    if args[name].is_null() {
        return Ok(default);
    }
    args[name]
        .as_bool()
        .with_context(|| format!("{name} must be boolean"))
}

fn live(record: &Value) -> bool {
    matches!(
        record["state"].as_str(),
        Some("starting" | "running" | "healthy" | "restarting" | "terminating")
    )
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    kind: &'static str,
    id: String,
}

impl Key {
    fn new(kind: &str, id: &str) -> Result<Self> {
        let kind = match kind {
            "process" => "process",
            "terminal" => "terminal",
            _ => bail!("unknown execution kind: {kind}"),
        };
        ensure!(
            !id.trim().is_empty() && !id.contains('\0'),
            "invalid execution identity"
        );
        Ok(Self {
            kind,
            id: id.into(),
        })
    }
}

#[derive(Default)]
struct State {
    child: Option<Arc<Process>>,
    launch_refused: bool,
    input: Input,
    stop: Option<bool>,
    done: bool,
    failure: Option<String>,
}

struct Job {
    key: Key,
    chat: String,
    owner: Value,
    backend: String,
    store: Arc<ExecutionStore>,
    state: Mutex<State>,
    resize_unconfirmed: std::sync::atomic::AtomicBool,
    wake: Condvar,
}

pub struct TerminalLease(std::sync::Weak<Job>);

impl TerminalLease {
    pub fn active(&self) -> bool {
        self.0.upgrade().is_some_and(|job| {
            let state = lock(&job.state);
            !state.done && state.stop.is_none() && state.child.is_some()
        })
    }
}

impl Job {
    fn record(&self) -> Result<Value> {
        let current = self.store.get(self.key.kind, &self.key.id, None)?;
        ensure!(
            current["owner"] == self.owner && current["backend_instance_id"] == self.backend,
            "execution reservation owner changed"
        );
        Ok(current)
    }

    fn event(&self, name: &str, payload: &Value) -> Result<()> {
        let kind = self.key.kind;
        self.store
            .record_action(kind, &self.key.id, &format!("{kind}.{name}"), payload)
    }

    fn transition(&self, state: &str, name: &str, mut change: Transition) -> Result<Value> {
        let kind = self.key.kind;
        change.event_type = format!("{kind}.{name}");
        self.store.transition(kind, &self.key.id, state, change)
    }

    fn retire(&self, registry: &Mutex<Registry>, outcome: Result<()>) {
        if let Err(err) = outcome {
            if let Err(cleanup) = self.failed(&err) {
                lock(&self.state).failure = Some(format!("{err}: {cleanup}"));
            }
        }
        let mut registry = lock(registry);
        registry.jobs.remove(&self.key);
        lock(&self.state).done = true;
        self.wake.notify_all();
    }
}

#[derive(Default)]
struct Registry {
    jobs: HashMap<Key, Arc<Job>>,
    retired_chats: HashSet<String>,
    closing: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct AdmissionLimits {
    pub total: Option<usize>,
    pub per_chat: Option<usize>,
}

impl AdmissionLimits {
    fn allows(&self, registry: &Registry, chat: &str) -> bool {
        self.total.is_none_or(|limit| registry.jobs.len() < limit)
            && self.per_chat.is_none_or(|limit| {
                registry
                    .jobs
                    .values()
                    .filter(|job| job.chat == chat)
                    .count()
                    < limit
            })
    }
}

pub struct ExecutionService {
    store: Arc<ExecutionStore>,
    backend: String,
    registry: Arc<Mutex<Registry>>,
    recovery_report: Value,
    limits: AdmissionLimits,
}

impl ExecutionService {
    pub fn new(store: Arc<ExecutionStore>, backend: impl Into<String>) -> Result<Self> {
        let backend = backend.into();
        ensure!(!backend.trim().is_empty(), "missing backend instance ID");
        Ok(Self {
            store,
            backend,
            registry: Arc::new(Mutex::new(Registry::default())),
            recovery_report: json!({"terminals":[], "processes":[]}),
            limits: AdmissionLimits::default(),
        })
    }

    pub fn store(&self) -> &ExecutionStore {
        &self.store
    }

    pub fn with_admission_limits(mut self, limits: AdmissionLimits) -> Self {
        self.limits = limits;
        self
    }

    pub fn with_recovery_report(mut self, report: Value) -> Self {
        self.recovery_report = report;
        self
    }

    pub fn recovery_report(&self) -> &Value {
        &self.recovery_report
    }

    pub fn capability_report(&self) -> Value {
        json!({
            "schema":"variant1.execution-host-capabilities.v1",
            "platform":if cfg!(windows){"nt"}else{"posix"},
            "windows_conpty_api_available":cfg!(windows)&&Process::pty_available(),
            "true_pty_preferred":true,"pipe_fallback_disclosed":true,
            "same_backend_reconnect":true,"durable_cursor_replay":true,
            "backend_restart_survival":false,
            "backend_restart_contract":"Lost process handles are fenced as unknown_effect.",
            "profiles":plan::profiles()
        })
    }

    pub fn activity_counts(&self) -> Option<(usize, usize)> {
        let registry = self.registry.try_lock().ok()?;
        let terminals = registry
            .jobs
            .keys()
            .filter(|key| key.kind == "terminal")
            .count();
        Some((terminals, registry.jobs.len() - terminals))
    }

    pub fn start_process(
        &self,
        owner: &Value,
        args: &Value,
        cancelled: impl Fn() -> bool,
    ) -> Result<Value> {
        let plan = Plan::process(owner, args, false)?;
        Ok(self.launch(plan, &cancelled)?.0)
    }

    pub fn open_terminal(
        &self,
        owner: &Value,
        args: &Value,
        cancelled: impl Fn() -> bool,
    ) -> Result<Value> {
        let plan = Plan::terminal(owner, args)?;
        Ok(self.launch(plan, &cancelled)?.0)
    }

    pub fn open_isolated_terminal(
        &self,
        owner: &Value,
        args: &Value,
        environment: std::collections::BTreeMap<String, String>,
        cancelled: impl Fn() -> bool,
    ) -> Result<(Value, TerminalLease)> {
        let mut plan = Plan::terminal(owner, args)?;
        ensure!(
            !args["argv"].is_null() && args["environment"].is_null() && plan.initial.is_empty(),
            "an isolated terminal requires explicit argv and no input"
        );
        plan.spec.env = environment;
        plan.spec.validate()?;
        let key = plan.key.clone();
        let (record, fresh) = self.launch(plan, &cancelled)?;
        ensure!(fresh, "terminal already exists");
        let job = self.job(&key)?;
        Ok((record, TerminalLease(Arc::downgrade(&job))))
    }

    fn launch(&self, plan: Plan, cancelled: &impl Fn() -> bool) -> Result<(Value, bool)> {
        self.launch_with_pty(plan, cancelled, Process::try_spawn_pty)
    }

    fn launch_with_pty(
        &self,
        mut plan: Plan,
        cancelled: &impl Fn() -> bool,
        spawn_pty: impl FnOnce(SpawnSpec) -> std::io::Result<Option<Process>>,
    ) -> Result<(Value, bool)> {
        ensure!(!cancelled(), "execution start was cancelled");
        let chat = plan.owner["scope"]["chat_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let job = {
            let mut registry = lock(&self.registry);
            ensure!(!registry.closing, "execution service is shutting down");
            ensure!(
                !registry.retired_chats.contains(&chat),
                "execution chat is retired"
            );
            let id = &plan.key.id;
            let allow_new = self.limits.allows(&registry, &chat);
            let reservation = if let Some(terminal) = &plan.terminal {
                self.store.reserve_terminal_if(
                    id,
                    &plan.owner,
                    terminal,
                    &self.backend,
                    allow_new,
                )?
            } else {
                self.store.reserve_process_if(
                    id,
                    &plan.owner,
                    &plan.recipe,
                    &self.backend,
                    allow_new,
                )?
            };
            if !reservation.fresh {
                let mut record = reservation.record;
                if !registry.jobs.contains_key(&plan.key)
                    && matches!(
                        record["initial_input"]["state"].as_str(),
                        Some("queued" | "writing" | "cancel_requested")
                    )
                {
                    record["initial_input"]["state"] = "unknown_effect".into();
                    record["initial_input"]["written_bytes"] = Value::Null;
                }
                return Ok((record, false));
            }
            let job = Arc::new(Job {
                key: plan.key.clone(),
                chat,
                owner: plan.owner.clone(),
                backend: self.backend.clone(),
                store: self.store.clone(),
                state: Mutex::new(State::default()),
                resize_unconfirmed: Default::default(),
                wake: Condvar::new(),
            });
            registry.jobs.insert(job.key.clone(), job.clone());
            job
        };
        let mut dispatched = false;
        let start = catch_unwind(AssertUnwindSafe(|| {
            job.activate(&mut plan, 1, cancelled, |plan| {
                if plan.spec.transport == Transport::Pty {
                    if let Some(child) = spawn_pty(plan.spec.clone())? {
                        dispatched = true;
                        return Ok(child);
                    }
                    self.permit_pipe_fallback(&job, cancelled)?;
                    plan.degrade_terminal()?;
                }
                let child = Process::spawn(plan.spec.clone())?;
                dispatched = true;
                Ok(child)
            })
        }))
        .unwrap_or_else(|_| {
            dispatched = true;
            Err(anyhow!("execution startup panicked"))
        });
        let record = match start {
            Ok(record) => record,
            Err(err) => {
                lock(&job.state).launch_refused = !dispatched;
                job.retire(&self.registry, Err(anyhow!("{err}")));
                return Err(if dispatched { after_launch(err) } else { err });
            }
        };
        let registry = self.registry.clone();
        let watcher = job.clone();
        let thread = thread::Builder::new()
            .name(format!("execution-{}", job.key.kind))
            .spawn(move || {
                let outcome = catch_unwind(AssertUnwindSafe(|| watcher.watch(plan)))
                    .unwrap_or_else(|_| Err(anyhow!("execution watcher panicked")));
                watcher.retire(&registry, outcome);
            });
        if let Err(err) = thread {
            job.retire(
                &self.registry,
                Err(anyhow!("watcher startup failed: {err}")),
            );
            return Err(after_launch(err.into()));
        }
        if cancelled() {
            job.request_stop(true, &|| false).map_err(after_launch)?;
            job.wait_stopped().map_err(after_launch)?;
            return Err(after_launch(anyhow!("execution start was cancelled")));
        }
        Ok((record, true))
    }

    fn job(&self, key: &Key) -> Result<Arc<Job>> {
        lock(&self.registry)
            .jobs
            .get(key)
            .cloned()
            .with_context(|| {
                format!(
                    "{} {} is not controllable in this backend",
                    key.kind, key.id
                )
            })
    }

    fn stop(&self, key: &Key, force: bool) -> Result<Value> {
        self.stop_unless_cancelled(key, force, &|| false)
    }

    fn stop_unless_cancelled(
        &self,
        key: &Key,
        force: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value> {
        let job = lock(&self.registry).jobs.get(key).cloned();
        if let Some(job) = job {
            job.request_stop(force, cancelled)?;
            job.wait_stopped()?;
        } else {
            let current = self.store.get(key.kind, &key.id, None)?;
            if live(&current) {
                ensure!(!cancelled(), "execution action cancelled");
                ensure!(
                    current["backend_instance_id"] == self.backend,
                    "execution belongs to a different backend"
                );
                self.store.transition(
                    key.kind,
                    &key.id,
                    "unknown_effect",
                    Transition {
                        recovery: Some(json!({"status":"live_runtime_missing","controllable":false,"pid":current["pid"]})),
                        event_type: format!("{}.live_runtime_missing", key.kind),
                        expected_revision: current["revision"].as_i64(),
                        ..Transition::default()
                    },
                )?;
                bail!("{} {} has no controllable runtime", key.kind, key.id);
            }
        }
        self.store.get(key.kind, &key.id, None)
    }

    pub fn delete_chat(&self, chat: &str) -> Result<usize> {
        if chat.trim().is_empty() {
            return Ok(0);
        }
        self.store.retire_chat(chat)?;
        let jobs = {
            let mut registry = lock(&self.registry);
            registry.retired_chats.insert(chat.to_owned());
            registry
                .jobs
                .values()
                .filter(|job| job.chat == chat)
                .cloned()
                .collect::<Vec<_>>()
        };
        Self::stop_all(&jobs)?;
        let (terminals, processes) = self.store.live_ids_for_chat(chat)?;
        for id in &terminals {
            self.stop(&Key::new("terminal", id)?, true)?;
        }
        for id in &processes {
            self.stop(&Key::new("process", id)?, true)?;
        }
        Ok(jobs.len() + terminals.len() + processes.len())
    }

    pub fn shutdown(&self) -> Result<()> {
        let jobs = {
            let mut registry = lock(&self.registry);
            registry.closing = true;
            registry.jobs.values().cloned().collect::<Vec<_>>()
        };
        Self::stop_all(&jobs)
    }

    fn stop_all(jobs: &[Arc<Job>]) -> Result<()> {
        let mut errors = Vec::new();
        for job in jobs {
            if let Err(e) = job.request_stop(true, &|| false) {
                errors.push(e.to_string());
            }
        }
        for job in jobs {
            if let Err(e) = job.wait_stopped() {
                errors.push(e.to_string());
            }
        }
        ensure!(
            errors.is_empty(),
            "execution cleanup failed: {}",
            errors.join(", ")
        );
        Ok(())
    }
}

impl Drop for ExecutionService {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

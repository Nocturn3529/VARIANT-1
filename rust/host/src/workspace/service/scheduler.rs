use super::{events, jobs, now, store, Inner, Lease, WorkService};
use anyhow::{anyhow, ensure, Context, Result};
use futures_util::{future::BoxFuture, FutureExt};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    future::Future,
    panic::AssertUnwindSafe,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, Weak,
    },
    time::Duration,
};
use tokio::{
    sync::watch,
    task::{spawn_blocking, JoinHandle, JoinSet},
};

#[cfg(test)]
mod shutdown_tests;

const POLL: Duration = Duration::from_millis(250);
const LEASE: Duration = Duration::from_secs(60);
const GRACE: Duration = Duration::from_secs(2);

pub type JobCommit = Box<
    dyn FnOnce(&Connection, &Value, &dyn Fn(&Value) -> Result<Value>) -> Result<Value>
        + Send
        + 'static,
>;

pub enum JobOutcome {
    Succeeded(Value),
    Confirmed(Value),
    Failed(String),
    Cancelled,
    UnknownEffect(String),
    Commit(JobCommit),
}

pub struct JobContext {
    service: WorkService,
    lease: Lease,
    job: Value,
    cancellation: watch::Receiver<bool>,
}

impl JobContext {
    pub fn job(&self) -> &Value {
        &self.job
    }

    pub async fn current(&self) -> Result<Value> {
        let service = self.service.clone();
        let lease = self.lease.clone();
        spawn_blocking(move || {
            service.access(|db| {
                let job = lease.validate(db, &service.0.worker, now()?)?;
                ensure!(job["status"] == "running", "job is no longer running");
                Ok(job)
            })
        })
        .await?
    }

    pub fn cancellation_requested(&self) -> bool {
        *self.cancellation.borrow()
    }

    pub async fn cancelled(&self) {
        let mut state = self.cancellation.clone();
        if !*state.borrow() {
            let _ = state.changed().await;
        }
    }

    pub async fn progress(&self, value: &Value) -> Result<()> {
        ensure!(!self.cancellation_requested(), "job cancelled");
        let fields = value.as_object().context("invalid progress")?.clone();
        let lease = self.lease.clone();
        let service = self.service.clone();
        spawn_blocking(move || {
            service.write(|db| {
                let at = now()?;
                let mut current = lease.validate(db, &service.0.worker, at)?;
                ensure!(
                    current["status"] == "running" && current["cancel_requested"] == false,
                    "job is not running"
                );
                let progress = current["progress"]
                    .as_object_mut()
                    .context("invalid saved progress")?;
                progress.extend(fields);
                let changed = db.execute(
                    "UPDATE work_job SET progress_json=?, revision=revision+1, updated_at=?
                 WHERE job_id=? AND revision=?",
                    params![
                        store::encode(&current["progress"])?,
                        at,
                        lease.job_id(),
                        current["revision"].as_i64()
                    ],
                )?;
                ensure!(changed == 1, "job progress conflict");
                events::job_change(
                    db,
                    lease.job_id(),
                    "job.progressed",
                    &json!({"actor":{"kind":"worker","id":service.0.worker.as_ref()}}),
                    Value::Null,
                )?;
                Ok(())
            })
        })
        .await?
    }
}

type Handler = Arc<dyn Fn(JobContext) -> BoxFuture<'static, JobOutcome> + Send + Sync>;
type Guard = Arc<dyn Fn(&Value) -> bool + Send + Sync>;
pub(super) type Sink = Arc<dyn Fn(Value) -> BoxFuture<'static, Result<()>> + Send + Sync>;

#[derive(Clone)]
struct Registration {
    limit: usize,
    handler: Handler,
    guard: Option<Guard>,
}

#[derive(Default)]
struct Registry {
    handlers: BTreeMap<String, Registration>,
    sink: Option<Sink>,
    sealed: bool,
    jobs: Option<JoinHandle<()>>,
    outbox: Option<JoinHandle<()>>,
}

pub(super) struct Dispatcher {
    registry: Mutex<Registry>,
    closed: AtomicBool,
    stop: watch::Sender<bool>,
}

impl Dispatcher {
    pub(super) fn new() -> Self {
        Self {
            registry: Mutex::default(),
            closed: AtomicBool::new(false),
            stop: watch::channel(false).0,
        }
    }

    fn configure(&self, action: impl FnOnce(&mut Registry) -> Result<()>) -> Result<()> {
        let mut registry = self
            .registry
            .lock()
            .map_err(|_| anyhow!("scheduler unavailable"))?;
        ensure!(
            !registry.sealed && !self.stopping(),
            "register work handlers before startup"
        );
        action(&mut registry)
    }

    pub(super) fn begin_shutdown(&self) {
        self.closed.store(true, Ordering::Release);
    }

    pub(super) fn stopping(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub(super) fn state(&self, active: usize) -> Value {
        let registry = self.registry.lock().unwrap_or_else(|e| e.into_inner());
        let running = registry
            .jobs
            .as_ref()
            .is_some_and(|task| !task.is_finished());
        json!({"running":running,"active_jobs":active,"registered_kinds":registry.handlers.keys().collect::<Vec<_>>()})
    }

    pub(super) fn start(&self, inner: &Arc<Inner>) -> Result<()> {
        self.configure(|registry| {
            registry.sealed = true;
            if !registry.handlers.is_empty() {
                registry.jobs = Some(tokio::spawn(run(
                    Arc::downgrade(inner),
                    registry.handlers.clone(),
                    self.stop.subscribe(),
                    inner.changed.subscribe(),
                )));
            }
            if let Some(sink) = &registry.sink {
                registry.outbox = Some(tokio::spawn(super::outbox::run(
                    Arc::downgrade(inner),
                    sink.clone(),
                    self.stop.subscribe(),
                    inner.changed.subscribe(),
                )));
            }
            Ok(())
        })
    }

    pub(super) async fn stop(&self) -> Result<()> {
        self.begin_shutdown();
        self.stop.send_replace(true);
        let (jobs, outbox) = {
            let mut registry = self
                .registry
                .lock()
                .map_err(|_| anyhow!("scheduler unavailable"))?;
            registry.handlers.clear();
            registry.sink.take();
            (registry.jobs.take(), registry.outbox.take())
        };
        let mut result = Ok(());
        for task in [jobs, outbox].into_iter().flatten() {
            if let Err(e) = task.await {
                result = Err(e.into());
            }
        }
        result
    }
}

impl WorkService {
    pub fn register_job_handler<F, Fut>(
        &self,
        kind: &str,
        max_concurrency: usize,
        handler: F,
    ) -> Result<()>
    where
        F: Fn(JobContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = JobOutcome> + Send + 'static,
    {
        self.register_job_handler_if(kind, max_concurrency, None, handler)
    }

    pub fn register_job_handler_if<F, Fut>(
        &self,
        kind: &str,
        max_concurrency: usize,
        guard: Option<Guard>,
        handler: F,
    ) -> Result<()>
    where
        F: Fn(JobContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = JobOutcome> + Send + 'static,
    {
        let kind = store::clean(kind, 240, true)?.to_owned();
        ensure!(max_concurrency > 0, "job concurrency must be positive");
        self.0.dispatch.configure(|registry| {
            ensure!(
                !registry.handlers.contains_key(&kind),
                "job handler already registered"
            );
            registry.handlers.insert(
                kind,
                Registration {
                    limit: max_concurrency.min(self.0.capacity),
                    guard,
                    handler: Arc::new(move |context| Box::pin(handler(context))),
                },
            );
            Ok(())
        })
    }

    pub fn register_event_sink<F, Fut>(&self, sink: F) -> Result<()>
    where
        F: Fn(Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.0.dispatch.configure(|registry| {
            ensure!(
                registry.sink.is_none(),
                "work event sink already registered"
            );
            registry.sink = Some(Arc::new(move |event| Box::pin(sink(event))));
            Ok(())
        })
    }

    fn admit(&self, eligible: &BTreeMap<String, Option<Guard>>) -> Result<Option<(Lease, Value)>> {
        let kinds = eligible.keys().map(String::as_str).collect::<Vec<_>>();
        self.reserve(|db| {
            let allowed = |kind: &str, id: &str| {
                let Some(guard) = &eligible[kind] else {
                    return Ok(true);
                };
                let job = store::job(db, id)?;
                Ok(std::panic::catch_unwind(AssertUnwindSafe(|| guard(&job))).unwrap_or(false))
            };
            let Some(lease) =
                jobs::claim(db, &self.0.worker, self.0.capacity, &kinds, LEASE, allowed)?
            else {
                return Ok(None);
            };
            let running = jobs::start(db, &lease, &self.0.worker, true)?;
            Ok(Some((lease, running)))
        })
    }

    fn conclude(&self, lease: &Lease, outcome: JobOutcome) -> Result<()> {
        self.write(|db| {
            let current = lease.validate(db, &self.0.worker, now()?)?;
            ensure!(current["status"] == "running", "job no longer running");
            let cancelled = current["cancel_requested"] == true;
            let (status, data) = match outcome {
                JobOutcome::UnknownEffect(error) => ("unknown_effect", json!({"error":error})),
                JobOutcome::Cancelled => ("cancelled", Value::Null),
                JobOutcome::Confirmed(data) if cancelled => ("cancelled", data),
                _ if cancelled => ("cancelled", Value::Null),
                JobOutcome::Confirmed(data) | JobOutcome::Succeeded(data) => ("succeeded", data),
                JobOutcome::Failed(error) => ("failed", json!({"error":error})),
                JobOutcome::Commit(_) if *self.0.dispatch.stop.borrow() => {
                    ("cancelled", Value::Null)
                }
                JobOutcome::Commit(commit) => {
                    let applied = std::panic::catch_unwind(AssertUnwindSafe(|| {
                        commit(db, &current, &|event| events::append(db, event))
                    }))
                    .map_err(|_| anyhow!("job commit interrupted"))??;
                    let status = match applied["status"].as_str() {
                        Some("succeeded") => "succeeded",
                        Some("failed") => "failed",
                        _ => anyhow::bail!("invalid job commit outcome"),
                    };
                    (status, applied)
                }
            };
            jobs::settle(db, lease, &self.0.worker, status, &data)?;
            Ok(())
        })
    }
}

async fn execute(
    service: WorkService,
    lease: Lease,
    job: Value,
    handler: Handler,
    mut stop: watch::Receiver<bool>,
) {
    let (signal, cancellation) = watch::channel(false);
    let context = JobContext {
        service: service.clone(),
        lease: lease.clone(),
        job,
        cancellation,
    };
    let outcome = if *stop.borrow() {
        JobOutcome::Cancelled
    } else {
        let invocation = AssertUnwindSafe(async move {
            if context.cancellation_requested() || context.service.0.dispatch.stopping() {
                return JobOutcome::Cancelled;
            }
            handler(context).await
        })
        .catch_unwind();
        let cancelled = service.cancelled(&lease);
        tokio::pin!(invocation, cancelled);
        let mut timer = tokio::time::interval(LEASE / 3);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        timer.tick().await;
        let run = loop {
            tokio::select! {
                biased;
                _=stop.changed()=>break None,
                _=&mut cancelled=>break None,
                result=&mut invocation=>break Some(result),
                _=timer.tick()=>{
                    let service=service.clone();
                    let lease=lease.clone();
                    if !matches!(spawn_blocking(move||service.heartbeat(&lease,None)).await,Ok(Ok(_))) { break None }
                }
            }
        };
        let result = match run {
            Some(result) => Some(result),
            None => {
                signal.send_replace(true);
                tokio::time::timeout(GRACE, &mut invocation).await.ok()
            }
        };
        match result {
            Some(Ok(outcome)) => outcome,
            Some(Err(_)) => {
                JobOutcome::UnknownEffect("handler interrupted before a receipt".into())
            }
            None => JobOutcome::UnknownEffect("handler did not confirm cancellation".into()),
        }
    };
    let finished = spawn_blocking(move || {
        if service.conclude(&lease, outcome).is_err() {
            service.settle(
                &lease,
                "unknown_effect",
                &json!({"error":"job result could not be confirmed"}),
            )?;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await;
    if !matches!(finished, Ok(Ok(()))) {
        eprintln!("[work] job no longer owned or settlement unavailable");
    }
}

async fn run(
    owner: Weak<Inner>,
    registry: BTreeMap<String, Registration>,
    mut stop: watch::Receiver<bool>,
    mut changed: watch::Receiver<u64>,
) {
    let mut active = JoinSet::new();
    let mut counts = BTreeMap::<String, usize>::new();
    while !*stop.borrow() {
        let Some(inner) = owner.upgrade() else { break };
        let service = WorkService(inner);
        while active.len() < service.0.capacity && !service.0.dispatch.stopping() {
            let eligible = registry
                .iter()
                .filter(|(kind, spec)| counts.get(*kind).copied().unwrap_or_default() < spec.limit)
                .map(|(kind, spec)| (kind.clone(), spec.guard.clone()))
                .collect::<BTreeMap<_, _>>();
            if eligible.is_empty() {
                break;
            }
            let scheduler = service.clone();
            let admitted = spawn_blocking(move || scheduler.admit(&eligible)).await;
            let (lease, job) = match admitted {
                Ok(Ok(Some(leased))) => leased,
                Ok(Ok(None)) => break,
                _ if service.0.dispatch.stopping() => break,
                _ => {
                    eprintln!("[work] scheduler admission failed");
                    break;
                }
            };
            let kind = job["kind"].as_str().unwrap_or_default().to_owned();
            let handler = registry[&kind].handler.clone();
            *counts.entry(kind.clone()).or_default() += 1;
            let worker = service.clone();
            let stopping = stop.clone();
            active.spawn(async move {
                execute(worker, lease, job, handler, stopping).await;
                kind
            });
        }
        if service.0.dispatch.stopping() {
            break;
        }
        drop(service);
        tokio::select! {
            biased;
            _=stop.changed()=>break,
            Some(result)=active.join_next(), if !active.is_empty()=>{
                if let Ok(kind)=result {
                    if let Some(count)=counts.get_mut(&kind){ *count=count.saturating_sub(1); }
                }
            }
            state=changed.changed()=>if state.is_err(){break},
            _=tokio::time::sleep(POLL)=>{}
        }
    }
    while active.join_next().await.is_some() {}
}

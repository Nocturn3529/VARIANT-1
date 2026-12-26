mod admission;
mod definitions;
mod document;
mod guard;
mod history;
mod pending;
mod schedule;

use super::{empty, service::WriteMode, text, JobContext, JobOutcome, WorkService};
use crate::sessions::now;
pub(super) use admission::manual_receipt;
pub use admission::Webhook;
use anyhow::{ensure, Context, Result};
use document::Document;
pub(super) use pending::python_result_pending;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use tokio::sync::{watch, Mutex as AsyncMutex};
use tokio::task::{spawn_blocking, JoinHandle};

pub(super) const KIND: &str = "automation.execute.v1";
type RouteValidator = Box<dyn Fn(&Value) -> bool + Send + Sync>;

#[derive(Debug)]
struct Rejected(String);

impl Rejected {
    fn new(code: &str) -> Self {
        Self(code.into())
    }
}

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Rejected {}

struct State {
    work: WorkService,
    route: OnceLock<RouteValidator>,
    executor: AtomicBool,
    cursor: AtomicI64,
    lanes: Mutex<HashMap<String, Weak<AsyncMutex<()>>>>,
    shutdown: watch::Sender<bool>,
    task: AsyncMutex<Option<JoinHandle<()>>>,
}

#[derive(Clone)]
pub struct AutomationService(Arc<State>);

impl AutomationService {
    pub async fn webhook(
        &self,
        token: String,
        request: String,
        payload: String,
    ) -> Result<Webhook> {
        let service = self.clone();
        spawn_blocking(move || {
            service.0.work.transaction(WriteMode::WhileOpen, |db| {
                ensure!(service.enabled(), "automation executor unavailable");
                let tasks = Document::tasks(service.0.work.automation_profile())?;
                admission::webhook(db, tasks, &token, &request, &payload, &service)
            })
        })
        .await?
    }

    pub fn enabled_task_count(document: &Value) -> Result<usize> {
        Document::enabled_tasks(document)
    }

    pub fn open(work: &WorkService) -> Result<Self> {
        work.access(|_| Ok(()))?;
        Ok(Self(Arc::new(State {
            work: work.clone(),
            route: OnceLock::new(),
            executor: AtomicBool::new(false),
            cursor: AtomicI64::new(0),
            lanes: Mutex::default(),
            shutdown: watch::channel(false).0,
            task: AsyncMutex::new(None),
        })))
    }

    pub fn set_route_validator<F>(&self, validate: F) -> Result<()>
    where
        F: Fn(&Value) -> bool + Send + Sync + 'static,
    {
        ensure!(
            !*self.0.shutdown.borrow() && !self.0.executor.load(Ordering::Acquire),
            "configure route validation before the executor"
        );
        self.0
            .route
            .set(Box::new(validate))
            .map_err(|_| anyhow::anyhow!("automation route validator already set"))
    }

    fn available(&self, route: &Value) -> bool {
        definitions::route_valid(route)
            && self.0.route.get().is_none_or(|validate| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| validate(route)))
                    .unwrap_or(false)
            })
    }

    pub fn register_executor<F, Fut>(&self, concurrency: usize, handler: F) -> Result<()>
    where
        F: Fn(JobContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = JobOutcome> + Send + 'static,
    {
        ensure!(!*self.0.shutdown.borrow(), "automation service stopped");
        let weak = Arc::downgrade(&self.0);
        let handler = Arc::new(handler);
        let gate = weak.clone();
        let eligible = Arc::new(move |job: &Value| {
            let Some(owner) = gate.upgrade() else {
                return false;
            };
            let task = &job["input_manifest"]["task"];
            if *owner.shutdown.borrow() {
                return false;
            }
            pending::matches_owner(job)
                && !python_result_pending(job)
                && Self(owner).available(&task["model_route"])
        });
        self.0
            .work
            .register_job_handler_if(KIND, concurrency, Some(eligible), move |context| {
                let weak = weak.clone();
                let handler = handler.clone();
                async move {
                    let Some(owner) = weak.upgrade() else {
                        return JobOutcome::Cancelled;
                    };
                    let service = Self(owner);
                    let id = text(&context.job()["owner"]["id"]);
                    let lane = {
                        let mut lanes = service.0.lanes.lock().unwrap_or_else(|e| e.into_inner());
                        lanes.retain(|_, lane| lane.strong_count() > 0);
                        let lane = lanes.get(&id).and_then(Weak::upgrade).unwrap_or_default();
                        lanes.insert(id.clone(), Arc::downgrade(&lane));
                        lane
                    };
                    let _guard = tokio::select! {
                        biased;
                        _ = context.cancelled() => return JobOutcome::Cancelled,
                        guard = lane.lock() => guard,
                    };
                    let job = context.job().clone();
                    if job["attempt"] != 1 || !empty(&job["progress"]) {
                        return JobOutcome::UnknownEffect(
                            "Prior automation attempt has no confirmed outcome.".into(),
                        );
                    }
                    let admission = service.clone();
                    let candidate = job.clone();
                    let ready = spawn_blocking(move || {
                        admission.0.work.access(|db| {
                            let document = Document::tasks(admission.0.work.automation_profile())?;
                            let Some(task) = document.find(&id) else {
                                return Ok(Some(false));
                            };
                            let starts:i64 = db.query_row(
                                "SELECT count(*) FROM work_event WHERE aggregate_kind='job' AND aggregate_id=? AND event_type='job.started'",
                                [text(&candidate["job_id"])], |row|row.get(0))?;
                            if starts != 1 {
                                return Ok(None);
                            }
                            ensure!(admission.available(&candidate["input_manifest"]["task"]["model_route"]),
                                "automation model unavailable");
                            admission::eligible(task, &candidate).map(Some)
                        })
                    })
                    .await;
                    match ready {
                        Ok(Ok(Some(true))) => {}
                        Ok(Ok(Some(false))) => return JobOutcome::Cancelled,
                        Ok(Ok(None)) => return JobOutcome::UnknownEffect(
                            "Automation start history cannot confirm a first attempt.".into()),
                        _ => {
                            return JobOutcome::Failed(
                                "Automation owner, model route or input is unavailable.".into(),
                            )
                        }
                    }
                    if *service.0.shutdown.borrow() || context.cancellation_requested() {
                        return JobOutcome::Cancelled;
                    }
                    let marker = json!({"native_automation_started":true,"checkpoint_scope":"job"});
                    if context.progress(&marker).await.is_err() || context.cancellation_requested() || !service.enabled()
                    {
                        return JobOutcome::Cancelled;
                    }
                    service.finish(&job, handler(context).await)
                }
            })?;
        self.0.executor.store(true, Ordering::Release);
        Ok(())
    }

    fn finish(&self, job: &Value, result: JobOutcome) -> JobOutcome {
        let JobOutcome::Succeeded(mut value) = result else {
            return result;
        };
        if !value.is_object() {
            value = json!({});
        }
        let status = value["status"]
            .as_str()
            .or_else(|| value["progress"]["status"].as_str())
            .unwrap_or("completed");
        let status = match status {
            "completed" | "ok" | "skipped" => status,
            "cancelled" | "canceled" => return JobOutcome::Cancelled,
            "truncated" | "unknown_effect" => {
                return JobOutcome::UnknownEffect("Automation completion unconfirmed.".into())
            }
            _ => return JobOutcome::Failed("Automation execution failed.".into()),
        };
        let summary = value
            .get("summary")
            .or_else(|| value.get("reply"))
            .or_else(|| value["progress"].get("summary"))
            .map(history::summary)
            .unwrap_or_default();
        value["progress"] = json!({
            "phase":"complete","status":status, "automation_finished":status,
            "automation_id":job["owner"]["id"], "trigger_source": job["input_manifest"]["trigger_source"],
            "native_automation_started":true,"summary":summary,
        });
        JobOutcome::Succeeded(value)
    }

    fn enabled(&self) -> bool {
        self.0.executor.load(Ordering::Acquire)
            && !*self.0.shutdown.borrow()
            && self.0.work.state()["started"] == true
    }

    pub fn is_due(task: &Value, at: f64) -> bool {
        schedule::is_due(task, at)
    }

    pub fn poll_due(&self, at: f64) -> Result<()> {
        if !self.enabled() {
            return Ok(());
        }
        self.0.work.transaction(WriteMode::WhileOpen, |db| {
            if !self.enabled() {
                return Ok(());
            }
            let tasks = Document::tasks(self.0.work.automation_profile())?;
            admission::poll(db, tasks, at, self)
        })?;
        self.0.work.access(|db| {
            let cursor = history::reconcile(
                self.0.work.automation_profile(),
                db,
                self.0.cursor.load(Ordering::Acquire),
            )?;
            self.0.cursor.store(cursor, Ordering::Release);
            Ok(())
        })
    }

    pub async fn start(&self) -> Result<()> {
        let mut task = self.0.task.lock().await;
        ensure!(!*self.0.shutdown.borrow(), "automation service stopped");
        if task.is_some() || !self.0.executor.load(Ordering::Acquire) {
            return Ok(());
        }
        ensure!(self.enabled(), "start work before automations");
        let weak = Arc::downgrade(&self.0);
        let mut shutdown = self.0.shutdown.subscribe();
        *task = Some(tokio::spawn(async move {
            while !*shutdown.borrow() {
                let Some(owner) = weak.upgrade() else { break };
                let result = spawn_blocking(move || Self(owner).poll_due(now()?)).await;
                if *shutdown.borrow() {
                    break;
                }
                if !matches!(result, Ok(Ok(()))) {
                    eprintln!("[automation] durable occurrence reconciliation pending");
                }
                tokio::select! {
                    _ = shutdown.changed() => break,
                    _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                }
            }
        }));
        Ok(())
    }

    pub fn with_disabled_worker<T>(
        &self,
        id: &str,
        apply: impl FnOnce(&Value) -> Result<T>,
    ) -> Result<T> {
        let reject = "automation unavailable for worker review";
        ensure!(!*self.0.shutdown.borrow() && !id.is_empty(), reject);
        self.0.work.write(|db| {
            let document = Document::tasks(self.0.work.automation_profile())?;
            let mut matches = document.rows().iter().filter(|row| text(&row["id"]) == id);
            let task = matches.next().context(reject)?;
            ensure!(
                matches.next().is_none()
                    && task["id"] == id
                    && task["enabled"] == false
                    && empty(&task["scheduled_claim"])
                    && empty(&task["trigger_claims"]),
                reject
            );
            let busy: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM work_job
             WHERE owner_kind='automation' AND owner_id=?1
             AND status NOT IN ('succeeded','failed','cancelled'))",
                [id],
                |r| r.get(0),
            )?;
            ensure!(!busy && !*self.0.shutdown.borrow(), reject);
            apply(task)
        })
    }

    pub fn begin_shutdown(&self) {
        self.0.shutdown.send_replace(true);
    }

    pub async fn shutdown(&self) -> Result<()> {
        self.begin_shutdown();
        let mut task = self.0.task.lock().await;
        if let Some(handle) = task.take() {
            handle.await?;
        }
        Ok(())
    }

    fn execute(
        &self,
        msg: &Value,
        route: Option<&Value>,
        action: &str,
        revisions: bool,
    ) -> Result<Vec<Value>> {
        ensure!(!*self.0.shutdown.borrow(), "automation service stopped");
        let request = text(&msg["request_id"]);
        let root = self.0.work.automation_profile();
        let id = text(&msg["id"]);
        if action == "list" || action == "history" {
            return self.0.work.access(|db| {
                if action == "history" {
                    if self.enabled() {
                        let cursor =
                            history::reconcile(root, db, self.0.cursor.load(Ordering::Acquire))?;
                        self.0.cursor.store(cursor, Ordering::Release);
                    }
                    return Ok(vec![history::list(root, msg)?]);
                }
                let tasks = Document::tasks(root)?;
                let mut value = definitions::listing(&tasks, revisions)?;
                if msg["include_latest"] == true && !tasks.rows().is_empty() {
                    value["latest_results"] = history::latest(root, &tasks).unwrap_or_default();
                }
                if msg["request_id"].is_string() && !request.is_empty() {
                    value["request_id"] = request.into();
                }
                Ok(vec![value])
            });
        }
        let mode = if action == "run" {
            WriteMode::Reservation
        } else {
            WriteMode::Normal
        };
        self.0.work.transaction(mode, |db| {
            if action == "run" {
                if msg.get("request_id").is_some() {
                    ensure!(
                        msg["request_id"].is_string()
                            && !request.trim().is_empty()
                            && request.chars().count() <= 256,
                        Rejected::new("invalid_request_id")
                    );
                    if let Some(receipt) = manual_receipt(db, &id, &request)? {
                        ensure!(
                            msg.get("expected_definition").is_none(),
                            Rejected::new("automation_run_unknown")
                        );
                        return Ok(vec![receipt]);
                    }
                }
                let tasks = guard::tasks(root, &id, msg)?;
                ensure!(
                    tasks.find(&id).is_some(),
                    Rejected::new("automation_not_found")
                );
                ensure!(
                    self.enabled(),
                    Rejected::new("automation_executor_unavailable")
                );
                let accepted =
                    admission::manual(db, &tasks, &id, &request, &|route| self.available(route))?;
                ensure!(self.enabled(), "automation service stopped");
                return Ok(vec![if request.is_empty() {
                    definitions::listing(&tasks, revisions)?
                } else {
                    accepted
                }]);
            }
            let mut tasks = guard::tasks(root, &id, msg)?;
            let route = route.filter(|value| self.available(value));
            let mut ack =
                json!({"type":"automation:accepted","action":action,"request_id":request});
            if action == "add" {
                let fields = definitions::add(&mut tasks, msg, route)?;
                for field in ["id", "create_request_id"] {
                    if let Some(value) = fields.get(field) {
                        ack[field] = value.clone();
                    }
                }
            } else {
                let pos = tasks
                    .rows()
                    .iter()
                    .position(|row| row["id"] == id)
                    .ok_or_else(|| Rejected::new("automation_not_found"))?;
                if action == "remove" {
                    tasks.rows_mut().remove(pos);
                    admission::cancel(db, &id, "automation_deleted")?;
                } else {
                    definitions::update(&mut tasks, pos, msg, route)?;
                    if msg.get("enabled").is_some_and(empty) {
                        admission::cancel(db, &id, "automation_disabled")?;
                    }
                }
                tasks.save()?;
            }
            Ok(vec![ack, definitions::listing(&tasks, revisions)?])
        })
    }

    pub async fn handle(&self, msg: &Value, route: Option<&Value>) -> Option<Vec<Value>> {
        self.handle_with_revisions(msg, route, false).await
    }

    pub async fn handle_with_revisions(
        &self,
        msg: &Value,
        route: Option<&Value>,
        revisions: bool,
    ) -> Option<Vec<Value>> {
        let kind = msg["type"].as_str()?;
        let action = match kind {
            "automation:list" => "list",
            "automations:history" => "history",
            "automation:add" => "add",
            "automation:update" | "automation:checked:update" => "update",
            "automation:remove" | "automation:checked:remove" => "remove",
            "automation:run" | "automation:checked:run" | "automation:run:get" => "run",
            _ => return None,
        };
        if !guard::valid(msg, revisions) {
            return Some(guard::error(msg, action, "automation_confirmation_invalid"));
        }
        if kind == "automation:run:get" {
            return Some(vec![self.0.work.handle(msg, "").await?]);
        }
        let task = msg.clone();
        let route = route.cloned();
        let service = self.clone();
        let result =
            spawn_blocking(move || service.execute(&task, route.as_ref(), action, revisions)).await;
        let error = match result
            .context("automation command interrupted")
            .and_then(|v| v)
        {
            Ok(mut frames) => {
                if let Some(expected) = msg.get("expected_definition") {
                    frames[0]["id"] = msg["id"].clone();
                    frames[0]["checked_definition"] = expected.clone();
                }
                return Some(frames);
            }
            Err(e) => e,
        };
        let fallback = if action == "run" {
            "automation_run_unknown"
        } else {
            "automation_persistence_failed"
        };
        let code = error.downcast_ref::<Rejected>().map_or(fallback, |e| &e.0);
        Some(guard::error(msg, action, code))
    }
}

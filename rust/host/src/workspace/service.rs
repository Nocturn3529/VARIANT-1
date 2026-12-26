mod automations;
mod extension_queue;
mod inference;
mod installation;
mod outbox;
mod scheduler;
mod scoped;
mod writer;

pub(super) use writer::WriteMode;

pub use scheduler::{JobCommit, JobContext, JobOutcome};
pub use scoped::job_metadata;

use super::jobs::Lease;
use super::{events, jobs, records, recovery, store, text, WorkReader};
use crate::sessions::now;
use anyhow::{anyhow, ensure, Context, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{watch, Semaphore};
use tokio::task::{spawn_blocking, JoinHandle};

struct Inner {
    profile: PathBuf,
    dispatch: scheduler::Dispatcher,
    reader: WorkReader,
    writer: Mutex<Option<store::Writer>>,
    worker: Arc<str>,
    capacity: usize,
    slots: Semaphore,
    started: AtomicBool,
    active: AtomicUsize,
    shutdown: watch::Sender<bool>,
    changed: watch::Sender<u64>,
    last: watch::Sender<Value>,
    task: tokio::sync::Mutex<Option<JoinHandle<()>>>,
}

#[derive(Clone)]
pub struct WorkService(Arc<Inner>);

impl WorkService {
    pub fn open(
        profile: impl AsRef<Path>,
        worker_id: &str,
        max_concurrency: usize,
    ) -> Result<Self> {
        let worker = Arc::from(store::clean(worker_id, 512, true)?);
        ensure!(max_concurrency > 0, "work capacity must be positive");
        let reader = WorkReader::from_profile(&profile);
        let writer = store::open(profile.as_ref(), &reader.database)?;
        Ok(Self(Arc::new(Inner {
            profile: profile.as_ref().canonicalize()?,
            dispatch: scheduler::Dispatcher::new(),
            reader,
            writer: Mutex::new(Some(writer)),
            worker,
            capacity: max_concurrency,
            slots: Semaphore::new(max_concurrency.min(32)),
            started: AtomicBool::new(false),
            active: AtomicUsize::new(0),
            shutdown: watch::channel(false).0,
            changed: watch::channel(0).0,
            last: watch::channel(json!({
                "recovered_jobs":0,"unknown_effect_jobs":0,"recovered_outbox_items":0,
                "recovered_operations":0,"ran_at":0.0
            }))
            .0,
            task: tokio::sync::Mutex::new(None),
        })))
    }

    pub(super) fn automation_profile(&self) -> &Path {
        &self.0.profile
    }

    pub(super) fn access<T>(&self, action: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut lock = self
            .0
            .writer
            .lock()
            .map_err(|_| anyhow!("work writer unavailable"))?;
        ensure!(!*self.0.shutdown.borrow(), "work service stopped");
        action(&mut lock.as_mut().context("work writer closed")?.db)
    }

    pub fn artifact(&self, request: &Value) -> Result<Value> {
        self.write(|db| {
            variant1_runtime::artifact_tools::versioned::apply(db, request, &|event| {
                events::append(db, event)
            })
        })
    }

    pub fn goal(&self, request: &Value) -> Result<Value> {
        self.write(|db| variant1_runtime::goals::apply(db, request))
    }

    // Goal commands use the same writer. Do not let a goal start between
    // validating the reviewed state and editing this chat's catalog.
    pub fn with_inactive_goal<T>(
        &self,
        chat: &str,
        apply: impl FnOnce(Option<(String, u64)>) -> Result<T>,
    ) -> Result<T> {
        self.access(|db| {
            let mut query = db.prepare_cached(
                "SELECT goal_id,version,status FROM chat_goal WHERE chat_id=? AND cleared_at IS NULL",
            )?;
            let mut rows = query.query([chat])?;
            let goal = if let Some(row) = rows.next()? {
                ensure!(
                    matches!(
                        row.get::<_, String>(2)?.as_str(),
                        "paused" | "blocked" | "budget_limited" | "usage_limited" | "complete"
                    ),
                    "session_busy"
                );
                Some((row.get(0)?, row.get(1)?))
            } else {
                None
            };
            ensure!(rows.next()?.is_none(), "session_busy");
            apply(goal)
        })
    }

    pub(super) fn child_reader(&self) -> Result<(&WorkReader, watch::Receiver<u64>)> {
        ensure!(!*self.0.shutdown.borrow(), "work service stopped");
        Ok((&self.0.reader, self.0.changed.subscribe()))
    }

    pub fn child(&self, request: &Value) -> Result<Value> {
        if matches!(
            request["action"].as_str(),
            Some("list" | "tree" | "wait" | "handle_wait")
        ) {
            let chat = store::field(request, "parent_chat_id", 512, true)?;
            ensure!(request["parent_chat_id"] == chat, "invalid parent chat");
            let (reader, _) = self.child_reader()?;
            let mut db = reader.open_readonly()?;
            let tx = db.transaction()?;
            super::validate_schema(&tx)?;
            let retired: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM work_retired_chat WHERE chat_id=?)",
                [chat],
                |row| row.get(0),
            )?;
            ensure!(!retired, "chat retired");
            return variant1_runtime::children::read_history(
                &tx,
                &self.0.profile.join("data/astb"),
                request,
            );
        }
        let mode = if matches!(
            request["action"].as_str(),
            Some("spawn" | "restart" | "send")
        ) {
            WriteMode::Reservation
        } else {
            WriteMode::Normal
        };
        self.transaction(mode, |db| {
            variant1_runtime::children::apply(
                db,
                request,
                &|req| {
                    ensure!(!self.0.dispatch.stopping(), "work service stopping");
                    jobs::enqueue(db, req)
                },
                &|req| {
                    let chat = store::field(req, "chat_id", 512, true)?;
                    let id = store::field(req, "job_id", 512, true)?;
                    let reason = store::field(req, "reason", 4000, false)?;
                    let job = jobs::cancel(db, chat, id, reason, &Value::Null)?
                        .context("unknown child job")?;
                    ensure!(
                        job["kind"] == variant1_runtime::children::JOB_KIND
                            && job["owner"]["kind"] == "child"
                            && job["owner"]["id"] == req["child_id"]
                            && job["scope"]["chat_id"] == chat
                            && job["job_id"] == id
                            && job["input_manifest"]["child_id"] == req["child_id"]
                            && job["input_manifest"]["generation"] == req["generation"],
                        "child job owner changed"
                    );
                    Ok(job)
                },
            )
        })
    }

    pub fn append_event(&self, event: &Value) -> Result<Value> {
        self.write(|db| events::append(db, event))
    }

    pub fn retire_chat_jobs(&self, chat: &str) -> Result<bool> {
        let chat = store::clean(chat, 512, true)?;
        self.write(|db| {
            db.execute(
                "INSERT OR IGNORE INTO work_retired_chat(chat_id,retired_at) VALUES(?,?)",
                rusqlite::params![chat, now()?],
            )?;
            let mut statement = db.prepare_cached(&format!(
                "SELECT job_id FROM work_job WHERE chat_id=?
                AND status IN ('queued','leased','running','waiting','paused') AND {}",
                jobs::compatible(db)?
            ))?;
            let jobs = statement
                .query_map([chat], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut pending = false;
            for id in jobs {
                let job = store::job(db, &id)?;
                ensure!(job["scope"]["chat_id"] == chat, "job chat changed");
                if job["kind"] == variant1_runtime::children::JOB_KIND {
                    ensure!(
                        job["cancel_requested"] == true,
                        "unconfirmed child cancellation"
                    );
                    pending = true;
                    continue;
                }
                let cancelled = jobs::cancel(db, chat, &id, "chat_deleted", &job["revision"])?
                    .context("missing chat job")?;
                pending |= cancelled["status"] != "cancelled";
            }
            Ok(pending)
        })
    }

    pub fn enqueue(&self, request: &Value) -> Result<Value> {
        self.reserve(|db| jobs::enqueue(db, request))
    }

    pub fn get(&self, id: &str) -> Result<Value> {
        self.access(|db| store::job(db, id))
    }

    pub fn existing_job(
        &self,
        chat: &str,
        kind: &str,
        owner_kind: &str,
        owner_id: &str,
        idempotency_key: &str,
    ) -> Result<Option<Value>> {
        ensure!(
            !chat.is_empty() && !idempotency_key.is_empty(),
            "a chat and idempotency key are required"
        );
        self.access(|db| {
            let mut query = db.prepare_cached(
                "SELECT * FROM work_job WHERE chat_id=? AND kind=? AND owner_kind=?
                 AND owner_id=? AND idempotency_key=?",
            )?;
            let mut rows = query.query([chat, kind, owner_kind, owner_id, idempotency_key])?;
            rows.next()?.map(records::job).transpose()
        })
    }

    pub fn claim(&self, kinds: &[&str], ttl: Duration) -> Result<Option<Lease>> {
        self.reserve(|db| {
            jobs::claim(db, &self.0.worker, self.0.capacity, kinds, ttl, |_, _| {
                Ok(true)
            })
        })
    }

    pub fn start_job(&self, lease: &Lease, sync_handler: bool) -> Result<Value> {
        self.reserve(|db| jobs::start(db, lease, &self.0.worker, sync_handler))
    }

    pub fn heartbeat(&self, lease: &Lease, progress: Option<&Value>) -> Result<Value> {
        self.write(|db| jobs::heartbeat(db, lease, &self.0.worker, progress))
    }

    pub fn settle(&self, lease: &Lease, status: &str, result: &Value) -> Result<Value> {
        self.write(|db| jobs::settle(db, lease, &self.0.worker, status, result))
    }

    pub fn cancel(
        &self,
        chat_id: &str,
        job_id: &str,
        reason: &str,
        expected_revision: Option<i64>,
    ) -> Result<Option<Value>> {
        self.cancel_chat_job(chat_id, job_id, reason, &json!(expected_revision))
    }

    fn cancel_chat_job(
        &self,
        chat: &str,
        job_id: &str,
        reason: &str,
        expected: &Value,
    ) -> Result<Option<Value>> {
        self.write(|db| {
            let job = store::job(db, job_id)?;
            if chat.is_empty() || job["scope"]["chat_id"] != chat {
                return Ok(None);
            }
            ensure!(
                expected.is_null() || job["revision"] == super::integer(expected, 0)?,
                "job revision changed"
            );
            if job["scope"] != records::normalized_scope(&json!({"chat_id":chat}))? {
                return Ok(None);
            }
            jobs::cancel(db, chat, job_id, reason, expected)
        })
    }

    pub async fn cancelled(&self, lease: &Lease) {
        let mut changed = self.0.changed.subscribe();
        loop {
            let service = self.clone();
            let lease = lease.clone();
            let result = spawn_blocking(move || {
                service.access(|db| {
                    let at = now()?;
                    let job = lease.validate(db, &service.0.worker, at)?;
                    ensure!(job["cancel_requested"] == false, "work cancelled");
                    let remaining = job["lease"]["expires_at"]
                        .as_f64()
                        .context("lease deadline missing")?
                        - at;
                    Ok(Duration::try_from_secs_f64(remaining)?)
                })
            })
            .await;
            let Ok(Ok(remaining)) = result else { return };
            tokio::select! {
                _ = tokio::time::sleep(remaining) => {},
                state = changed.changed() => {if state.is_err(){return}},
            }
        }
    }

    pub fn reconcile(&self) -> Result<Value> {
        self.reconcile_with(WriteMode::Normal)
    }

    fn reconcile_with(&self, mode: WriteMode) -> Result<Value> {
        let report = self.transaction(mode, |db| recovery::reconcile(db, now()?))?;
        self.0.last.send_replace(report.clone());
        Ok(report)
    }

    pub fn active_jobs(&self) -> usize {
        self.0.active.load(Ordering::Acquire)
    }

    pub fn state(&self) -> Value {
        let started = self.0.started.load(Ordering::Acquire) && !self.0.dispatch.stopping();
        json!({
            "schema":"variant1.work-runtime.v1", "started":started, "worker_id": self.0.worker.as_ref(),
            "scheduler":self.0.dispatch.state(self.active_jobs()),
            "periodic_recovery_running":started, "last_recovery": *self.0.last.borrow(),
            "scope":records::normalized_scope(&Value::Null).unwrap_or_default()
        })
    }

    pub async fn disable_dispatch(&self) -> Result<()> {
        let task = self.0.task.lock().await;
        ensure!(
            task.is_none() && !self.0.started.load(Ordering::Acquire),
            "work service already started"
        );
        self.0.dispatch.stop().await
    }

    pub async fn start(&self) -> Result<()> {
        let mut task = self.0.task.lock().await;
        let mut stop = self.0.shutdown.subscribe();
        ensure!(!*stop.borrow(), "work service stopped");
        if task.is_some() {
            return Ok(());
        }
        ensure!(!self.0.dispatch.stopping(), "work dispatch disabled");
        let service = self.clone();
        spawn_blocking(move || service.reconcile()).await??;
        self.0.dispatch.start(&self.0)?;
        let weak = Arc::downgrade(&self.0);
        *task = Some(tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stop.changed()=>break,
                    _ = tokio::time::sleep(Duration::from_secs(5))=>{}
                }
                let Some(inner) = weak.upgrade() else { break };
                let background = WorkService(inner.clone());
                let result =
                    spawn_blocking(move || background.reconcile_with(WriteMode::WhileOpen)).await;
                if inner.dispatch.stopping() {
                    break;
                }
                if !matches!(result, Ok(Ok(_))) {
                    eprintln!("[work] periodic reconciliation failed");
                }
            }
        }));
        self.0.started.store(true, Ordering::Release);
        Ok(())
    }

    pub fn begin_shutdown(&self) {
        self.0.dispatch.begin_shutdown();
        self.0.started.store(false, Ordering::Release);
    }

    pub async fn shutdown(&self) -> Result<()> {
        self.begin_shutdown();
        let mut task = self.0.task.lock().await;
        let stopped = self.0.dispatch.stop().await;
        self.0.shutdown.send_replace(true);
        self.0.changed.send_modify(|rev| *rev = rev.wrapping_add(1));
        self.0.slots.close();
        let joined = if let Some(handle) = task.take() {
            handle.await
        } else {
            Ok(())
        };
        let inner = self.0.clone();
        spawn_blocking(move || {
            inner
                .writer
                .lock()
                .map_err(|_| anyhow!("work writer unavailable"))?
                .take();
            inner.active.store(0, Ordering::Release);
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        joined?;
        stopped
    }

    async fn cancel_command(&self, msg: &Value, chat_id: &str) -> Result<Value> {
        let job = text(&msg["job_id"]).trim().to_owned();
        let request = text(&msg["request_id"]);
        let reject = |err: &str| json!({"type":"work:rejected","request_id":request,"error":err});
        if job.is_empty() || request.is_empty() {
            return Ok(reject("request_id_and_job_id_required"));
        }
        if ["chat_id", "session_id"].iter().any(|key| {
            msg.get(key).is_some_and(|v| {
                v.as_str()
                    .is_none_or(|s| !s.trim().is_empty() && s.trim() != chat_id)
            })
        }) {
            return Ok(reject("job_outside_active_chat"));
        }
        let service = self.clone();
        let chat = chat_id.to_owned();
        let reason = text(&msg["reason"]);
        let revision = msg["expected_version"].clone();
        let result =
            spawn_blocking(move || service.cancel_chat_job(&chat, &job, &reason, &revision))
                .await??;
        let Some(job) = result else {
            return Ok(reject("job_outside_active_chat"));
        };
        Ok(
            json!({"type":"work:accepted","request_id":request,"operation":"job.cancel","job":super::public_job(job)}),
        )
    }

    pub async fn handle(&self, msg: &Value, chat_id: &str) -> Option<Value> {
        let kind = msg["type"].as_str()?;
        if !matches!(
            kind,
            "work:get" | "work:events" | "work:jobs" | "work:job:cancel" | "automation:run:get"
        ) {
            return None;
        }
        let Ok(_slot) = self.0.slots.acquire().await else {
            return Some(super::failure(msg, kind));
        };
        if kind == "automation:run:get" {
            return Some(self.automation_receipt(msg).await);
        }
        if kind == "work:job:cancel" {
            return Some(
                self.cancel_command(msg, chat_id)
                    .await
                    .unwrap_or_else(|_| super::failure(msg, kind)),
            );
        }
        let state = if kind == "work:get" {
            self.state()
        } else {
            Value::Null
        };
        self.0.reader.handle(msg, chat_id, Some(&state)).await
    }
}

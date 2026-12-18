mod process;

use super::{CellRequest, KernelManager};
use crate::output::OutputLimits;
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use variant1_execution_hosts::{JobLimitReport, JobLimits, Process};

pub(super) struct QueueEntry(Arc<AtomicUsize>);

impl QueueEntry {
    pub fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::AcqRel);
        Self(count.clone())
    }
}

impl Drop for QueueEntry {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn ratio(n: u64, limit: u64) -> f64 {
    ((n.min(limit) as f64 / limit.max(1) as f64) * 1e6).round() / 1e6
}

fn generation_limits(generation: u64, report: JobLimitReport) -> Value {
    let status = if report.requested == JobLimits::default() {
        "disabled"
    } else if report.applied.is_some() {
        "applied"
    } else {
        "unsupported"
    };
    let applied = report.applied.unwrap_or_default();
    json!({
        "generation": generation,
        "ownership": if report.applied.is_some() { "windows_job" } else { "posix_session" },
        "status": status,
        "requested": report.requested,
        "applied": {
            "process_memory_bytes": (applied.process_memory_bytes > 0).then_some(applied.process_memory_bytes),
            "job_memory_bytes": (applied.job_memory_bytes > 0).then_some(applied.job_memory_bytes),
            "max_processes": (applied.max_processes > 0).then_some(applied.max_processes),
            "cpu_percent": (applied.cpu_percent > 0).then_some(applied.cpu_percent)
        }
    })
}

struct State {
    used: Instant,
    current: Value,
    snapshot: Value,
    output: Value,
    tail: VecDeque<Value>,
    bytes: usize,
    stale: usize,
    syncs: u64,
    skipped: u64,
}

pub(super) struct Monitor {
    child: Weak<Process>,
    created: Instant,
    workspace: Value,
    limits: Value,
    memory_limit: Option<u64>,
    state: Mutex<State>,
}

impl Monitor {
    pub fn new(child: &Arc<Process>, request: &CellRequest) -> Result<Arc<Self>> {
        Ok(Arc::new(Self::for_generation(
            Arc::downgrade(child),
            request.workspace()?,
            request.generation,
            child.job_limits(),
        )))
    }

    fn for_generation(
        child: Weak<Process>,
        workspace: Value,
        generation: u64,
        report: JobLimitReport,
    ) -> Self {
        let created = Instant::now();
        let memory = report.requested.process_memory_bytes;
        Self {
            child,
            created,
            workspace,
            limits: generation_limits(generation, report),
            memory_limit: (memory > 0).then_some(memory),
            state: Mutex::new(State {
                used: created,
                current: Value::Null,
                snapshot: Value::Null,
                output: json!({}),
                tail: VecDeque::new(),
                bytes: 0,
                stale: 0,
                syncs: 0,
                skipped: 0,
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn fingerprint(&self) -> &Value {
        &self.workspace["workspace_fingerprint"]
    }

    pub fn touch(&self) {
        self.state().used = Instant::now();
    }

    pub fn begin(&self, req: &CellRequest) {
        let code = req
            .code
            .lines()
            .find(|s| !s.trim().is_empty())
            .unwrap_or_default();
        let label = crate::display::text(&json!(code), 120, false);
        let mut state = self.state();
        state.used = Instant::now();
        state.current = json!({"execution_id":req.execution_id,"run_id":req.run_id,
            "outer_tool_call_id":req.outer_tool_call_id,"started_at":now(),"label":label});
    }

    pub fn sync(&self, changed: bool) {
        let mut state = self.state();
        if changed {
            state.syncs += 1;
        } else {
            state.skipped += 1;
        }
    }

    pub fn finish(
        &self,
        id: &str,
        details: &mut Value,
        artifact_bytes: u64,
        limits: &OutputLimits,
    ) {
        let mut state = self.state();
        state.current = Value::Null;
        state.used = Instant::now();
        let stats = &mut details["truncation"];
        stats["stale_events"] = json!(
            stats["stale_events"].as_u64().unwrap_or_default()
                + std::mem::take(&mut state.stale) as u64
        );
        let projection = stats["admitted_bytes"].as_u64().unwrap_or_default();
        let truncated = ["dropped_bytes", "dropped_events", "worker_dropped_bytes"]
            .iter()
            .any(|k| stats[*k].as_u64().unwrap_or_default() > 0);
        state.output = json!({"execution_id":id,"projection_bytes":projection,
            "projection_limit_bytes":limits.max_cell_bytes,"projection_ratio":ratio(projection,limits.max_cell_bytes as u64),
            "artifact_bytes":artifact_bytes,"artifact_limit_bytes":limits.max_cell_artifact_bytes,
            "artifact_ratio":ratio(artifact_bytes,limits.max_cell_artifact_bytes as u64),"truncated":truncated});
    }

    pub fn accept(&self, event: &Value) -> bool {
        let kind = event["type"].as_str().unwrap_or_default();
        if kind == "resource_snapshot" {
            let input = &event["content"];
            if input["schema"] == "variant1.kernel-resource-snapshot.v1" {
                let ns = &input["namespace"];
                let process = &input["process"];
                let mut measurement = json!({});
                for key in ["rss_bytes", "virtual_bytes", "threads"] {
                    if let Some(value) = process[key].as_u64() {
                        measurement[key] = value.into();
                    }
                }
                for key in ["cpu_user_s", "cpu_system_s"] {
                    if let Some(value) =
                        process[key].as_f64().filter(|v| v.is_finite() && *v >= 0.0)
                    {
                        measurement[key] = value.into();
                    }
                }
                let contributors:Vec<_>=ns["contributors"].as_array().into_iter().flatten().filter(|v|v.is_object()).take(20).map(|v|json!({
                    "name":crate::display::text(&v["name"],256,false),"type":crate::display::text(&v["type"],500,false),
                    "estimated_bytes":v["estimated_bytes"].as_u64().unwrap_or_default(),
                    "basis":crate::display::text(&v["basis"],80,false)
                })).collect();
                self.state().snapshot = json!({"received_at":now(),"process":measurement,
                    "namespace":{"values":ns["values"].as_u64().unwrap_or_default(),
                        "estimated_bytes":ns["estimated_bytes"].as_u64().unwrap_or_default(),
                        "contributors":contributors,"contributors_truncated":ns["contributors_truncated"]==true}});
            }
            return true;
        }
        if !matches!(kind, "stdout" | "stderr") {
            return false;
        }
        let mut state = self.state();
        let origin = event["id"].as_str().filter(|id| !id.is_empty());
        if origin.is_some() && event["id"] == state.current["execution_id"] {
            return false;
        }
        let body = event["data"]["text/plain"]
            .as_str()
            .or_else(|| event["text"].as_str())
            .unwrap_or_default();
        let start = body.ceil_char_boundary(body.len().saturating_sub(4096));
        let text = crate::display::text(&json!(&body[start..]), 4096, false);
        state.bytes += text.len();
        state.stale = state.stale.saturating_add(1);
        state
            .tail
            .push_back(json!({"type":kind,"origin_id":origin,"text":text,"received_at":now()}));
        while state.tail.len() > 64 || state.bytes > 65536 {
            let Some(stale) = state.tail.pop_front() else {
                break;
            };
            state.bytes -= stale["text"].as_str().unwrap_or("").len();
        }
        true
    }

    pub fn idle(&self) -> Duration {
        self.state().used.elapsed()
    }
    pub fn age(&self) -> Duration {
        self.created.elapsed()
    }

    fn describe(&self, result: &mut Value) {
        let live = self.child.upgrade().and_then(|child| {
            process::measure(&child, u32::try_from(result["pid"].as_u64()?).ok()?)
        });
        let state = self.state();
        let snapshot = &state.snapshot;
        let mut measurement = snapshot
            .get("process")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let (mut source, mut at) = if measurement.as_object().is_some_and(|m| !m.is_empty()) {
            ("worker_snapshot", snapshot["received_at"].clone())
        } else {
            ("unavailable", Value::Null)
        };
        let mut tree = json!({"rss_bytes":null,"processes":null,"complete":false});
        if let Some((values, group)) = live {
            if let Some(fields) = values.as_object() {
                for (key, value) in fields {
                    measurement[key] = value.clone();
                }
            }
            tree = group;
            source = "live_interpreter";
            at = json!(now());
        }
        let ns=snapshot.get("namespace").cloned().unwrap_or_else(||json!({"values":0,"estimated_bytes":0,"contributors":[],"contributors_truncated":false}));
        let estimate = ns["estimated_bytes"].as_u64().unwrap_or_default();
        let capsule_limit = 32 * 1024 * 1024;
        let limit = self.memory_limit;
        let pressure = limit
            .zip(measurement["rss_bytes"].as_u64())
            .map(|(bytes, rss)| ratio(rss, bytes));
        result["resources"] = json!({"schema":"variant1.kernel-resource-status.v1",
            "measurement_source":source,"sampled_at":at,"process":measurement,"namespace":ns,
            "tree":tree,"snapshot_received_at":snapshot["received_at"],"output":state.output,"limits":self.limits,
            "pressure":{"process_memory_ratio":pressure,"process_memory_limit_bytes":limit,
                "process_memory_basis":"interpreter_rss_over_requested_process_memory",
                "capsule_estimate_ratio":ratio(estimate,capsule_limit),"capsule_limit_bytes":capsule_limit}});
        result["current_cell"] = state.current.clone();
        result["age_s"] = json!(self.age().as_secs_f64());
        result["idle_s"] = json!(state.used.elapsed().as_secs_f64());
        result["namespace_sync"] = json!({"performed":state.syncs,"skipped":state.skipped});
        let tail: Vec<_> = state
            .tail
            .iter()
            .skip(state.tail.len().saturating_sub(4))
            .collect();
        result["background_output"] = json!({"events":state.tail.len(),"retained_bytes":state.bytes,
            "tail":tail,"latest_at":state.tail.back().map(|v|&v["received_at"])});
        for field in [
            "workspace_root",
            "workspace_roots",
            "workspace_revision",
            "workspace_fingerprint",
        ] {
            result[field] = self.workspace[field].clone();
        }
    }
}

impl KernelManager {
    pub fn status(&self, chat_id: &str) -> Result<Value> {
        let continuity = self.continuity_status(chat_id);
        let mut result = self.live_status(chat_id)?;
        if let Ok(mut continuity) = continuity {
            for key in [
                "latest_checkpoint",
                "latest_recoverable_checkpoint",
                "latest_capsule",
                "latest_auto_restore",
                "legacy_recovery",
            ] {
                result[key] = continuity[key].take();
            }
        }
        Ok(result)
    }

    pub fn live_status(&self, chat_id: &str) -> Result<Value> {
        let mut result = json!({"state":"absent","generation":0,"pid":null,
            "runtime_profile":super::worker::profile(&self.0.config.profile)?});
        let running = {
            let registry = self.registry()?;
            let Some(session) = registry.sessions.get(chat_id) else {
                return Ok(result);
            };
            if session.tombstone.is_cancelled() {
                return Ok(result);
            }
            let state = match session.worker.try_lock() {
                Ok(slot) if slot.as_ref().is_some_and(super::Worker::live) => "ready",
                Ok(_) => return Ok(result),
                Err(_) if session.pid.is_some() => "busy",
                Err(_) => "starting",
            };
            result["state"] = json!(state);
            result["generation"] = json!(session.generation);
            result["pid"] = json!(session.pid);
            result["queued_cells"] = json!(session.waiters.load(Ordering::Acquire));
            result["last_exit"] = session.last_exit.clone();
            session.monitor.clone()
        };
        if let Some(monitor) = running {
            monitor.describe(&mut result);
        }
        Ok(result)
    }

    pub fn activity_counts(&self) -> Option<(usize, usize)> {
        let registry = self.0.registry.try_lock().ok()?;
        let (mut busy, mut idle) = (0, 0);
        for session in registry.sessions.values() {
            if session.waiters.load(Ordering::Acquire) > 0 {
                busy += 1;
                continue;
            }
            match session.worker.try_lock() {
                Err(_) => busy += 1,
                Ok(slot) if slot.is_some() => idle += 1,
                Ok(_) => {}
            }
        }
        Some((busy, idle))
    }

    pub fn live_inventory(&self) -> Result<Vec<Value>> {
        let mut chats: Vec<_> = self.registry()?.sessions.keys().cloned().collect();
        chats.sort();
        let mut rows = Vec::new();
        for chat in chats {
            let mut row = self.status(&chat)?;
            if row["state"] == "absent" {
                continue;
            }
            let history = self.history(&chat, 0, 1, Some(1), false)?;
            let mut last = Value::Null;
            if let Some(cell) = history["items"].get(0) {
                for key in [
                    "execution_id",
                    "status",
                    "duration_ms",
                    "error_code",
                    "completed_at",
                ] {
                    last[key] = cell[key].clone();
                }
            }
            row["last_cell"] = last;
            row["chat_id"] = json!(chat);
            rows.push(row);
        }
        Ok(rows)
    }
}

pub struct KernelPin {
    _guard: QueueEntry,
}

impl KernelManager {
    pub fn pin_chat(&self, chat_id: &str) -> Result<KernelPin> {
        self.generation(chat_id)?;
        let registry = self.registry()?;
        let session = registry
            .sessions
            .get(chat_id)
            .ok_or_else(|| anyhow::anyhow!("chat is no longer registered"))?;
        anyhow::ensure!(!session.tombstone.is_cancelled(), "kernel chat tombstoned");
        Ok(KernelPin {
            _guard: QueueEntry::new(&session.pins),
        })
    }

    pub async fn reap_idle(&self) -> Result<usize> {
        let _active = self.0.active.read().await;
        let _capacity = self.0.capacity.lock().await;
        let mut count = 0;
        while self.evict_candidate(false).await? {
            count += 1;
        }
        Ok(count)
    }

    pub(super) async fn reserve_capacity(
        &self,
    ) -> Result<Option<tokio::sync::OwnedSemaphorePermit>> {
        let Some(live) = &self.0.live else {
            return Ok(None);
        };
        let _capacity = self.0.capacity.lock().await;
        loop {
            if let Ok(permit) = live.clone().try_acquire_owned() {
                return Ok(Some(permit));
            }
            anyhow::ensure!(
                self.evict_candidate(true).await?,
                "all admitted kernel slots are busy or pinned by active runs"
            );
        }
    }

    async fn evict_candidate(&self, for_capacity: bool) -> Result<bool> {
        let config = &self.0.config;
        let reason = if for_capacity {
            "capacity_eviction"
        } else {
            "idle_or_absolute_eviction"
        };
        let (worker, _lease) = {
            let mut registry = self.registry()?;
            let mut candidates = Vec::new();
            for (id, session) in &registry.sessions {
                let Some(stats) = session.monitor.as_ref() else {
                    continue;
                };
                if session.tombstone.is_cancelled()
                    || session.pins.load(Ordering::Acquire) > 0
                    || session.waiters.load(Ordering::Acquire) > 0
                {
                    continue;
                }
                let idle = stats.idle();
                if for_capacity
                    || (!config.idle_lifetime.is_zero() && idle >= config.idle_lifetime)
                    || (!config.absolute_lifetime.is_zero()
                        && stats.age() >= config.absolute_lifetime)
                {
                    candidates.push((std::cmp::Reverse(idle), id.clone()));
                }
            }
            candidates.sort_unstable();
            let Some((id, mut locked)) = candidates.into_iter().find_map(|(_, id)| {
                let guard = registry.sessions[&id]
                    .worker
                    .clone()
                    .try_lock_owned()
                    .ok()?;
                guard.as_ref()?;
                Some((id, guard))
            }) else {
                return Ok(false);
            };
            registry.sessions.get_mut(&id).unwrap().advance(reason);
            (locked.take().unwrap(), locked)
        };
        worker
            .retire_with_checkpoint(&self.ledger()?, reason, config.shutdown_grace)
            .await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_snapshots_clear_stale_usage_and_preserve_measured_zeroes() {
        let monitor = Monitor::for_generation(
            Weak::new(),
            json!({}),
            7,
            JobLimitReport {
                requested: JobLimits {
                    process_memory_bytes: 100,
                    ..JobLimits::default()
                },
                applied: None,
            },
        );
        let mut status = json!({});
        monitor.describe(&mut status);
        assert_eq!(status["resources"]["measurement_source"], "unavailable");
        assert!(status["resources"]["pressure"]["process_memory_ratio"].is_null());
        let sample = |process: Value| {
            assert!(monitor.accept(&json!({
                "type":"resource_snapshot",
                "content":{"schema":"variant1.kernel-resource-snapshot.v1",
                    "process":process,"namespace":{"values":2}}
            })));
            let mut view = json!({});
            monitor.describe(&mut view);
            view["resources"].take()
        };
        let measured = sample(json!({"rss_bytes":75,"threads":1}));
        assert_eq!(measured["pressure"]["process_memory_ratio"], 0.75);
        let missing = sample(json!({}));
        assert_eq!(missing["measurement_source"], "unavailable");
        assert_eq!(missing["process"], json!({}));
        assert!(missing["sampled_at"].is_null());
        assert!(missing["snapshot_received_at"].is_number());
        assert_eq!(missing["namespace"]["values"], 2);
        assert!(missing["pressure"]["process_memory_ratio"].is_null());
        let zero = sample(json!({"rss_bytes":0,"cpu_user_s":0.0}));
        assert_eq!(zero["measurement_source"], "worker_snapshot");
        assert_eq!(zero["process"]["rss_bytes"], 0);
        assert_eq!(zero["process"]["cpu_user_s"], 0.0);
        assert_eq!(zero["pressure"]["process_memory_ratio"], 0.0);
        let partial =
            sample(json!({"rss_bytes":null,"virtual_bytes":false,"cpu_system_s":-1,"threads":4}));
        assert_eq!(partial["process"], json!({"threads":4}));
        assert!(partial["pressure"]["process_memory_ratio"].is_null());
        assert_eq!(partial["limits"], measured["limits"]);
    }

    #[test]
    fn policy_distinguishes_disabled_fields_from_accepted_and_unsupported_limits() {
        let requested = JobLimits {
            process_memory_bytes: 1024,
            cpu_percent: 105,
            ..JobLimits::default()
        };
        let applied = JobLimits {
            cpu_percent: 100,
            ..requested
        };
        let job = generation_limits(
            9,
            JobLimitReport {
                requested,
                applied: Some(applied),
            },
        );
        assert_eq!(job["generation"], 9);
        assert_eq!(job["requested"]["cpu_percent"], 105);
        assert_eq!(job["applied"]["cpu_percent"], 100);
        assert_eq!(job["applied"]["process_memory_bytes"], 1024);
        assert!(job["applied"]["job_memory_bytes"].is_null());
        assert!(job["applied"]["max_processes"].is_null());
        assert_eq!(job["status"], "applied");
        let session = generation_limits(
            10,
            JobLimitReport {
                requested,
                applied: None,
            },
        );
        assert_eq!(session["status"], "unsupported");
        assert_eq!(session["requested"], job["requested"]);
        assert!(session["applied"]
            .as_object()
            .unwrap()
            .values()
            .all(Value::is_null));
        for applied in [None, Some(JobLimits::default())] {
            let view = generation_limits(
                11,
                JobLimitReport {
                    requested: JobLimits::default(),
                    applied,
                },
            );
            assert_eq!(view["status"], "disabled");
            assert!(view["applied"]
                .as_object()
                .unwrap()
                .values()
                .all(Value::is_null));
        }
    }
}

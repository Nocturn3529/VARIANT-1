use super::{KernelManager, Value};
use anyhow::{ensure, Context, Result};
use serde_json::json;
use std::sync::atomic::Ordering;
use tokio::time::timeout;

pub(crate) enum CatalogEdit {
    Reset,
    Rebase,
}

impl KernelManager {
    pub fn recent_cells(&self, chat_id: &str) -> Result<Value> {
        self.ledger()?.recent_cells(chat_id)
    }

    pub fn history_head(&self, chat_id: &str) -> Result<u64> {
        self.ledger()?.history_head(chat_id)
    }

    pub fn history_through(
        &self,
        chat_id: &str,
        after_sequence: u64,
        limit: usize,
        tail: Option<usize>,
        labels: bool,
        through_sequence: Option<u64>,
    ) -> Result<Value> {
        self.ledger()?.history_through(
            chat_id,
            after_sequence,
            limit,
            tail,
            labels,
            through_sequence,
        )
    }

    pub fn history(
        &self,
        chat_id: &str,
        after_sequence: u64,
        limit: usize,
        tail: Option<usize>,
        labels: bool,
    ) -> Result<Value> {
        self.history_through(chat_id, after_sequence, limit, tail, labels, None)
    }

    pub fn interrupt(
        &self,
        chat_id: &str,
        expected_generation: Option<u64>,
        intent: &str,
    ) -> Result<Value> {
        self.interrupt_current(chat_id, expected_generation, None, intent)
    }

    pub fn interrupt_execution(
        &self,
        chat_id: &str,
        generation: u64,
        execution_id: &str,
    ) -> Result<Value> {
        ensure!(
            generation > 0 && !execution_id.is_empty(),
            "invalid cell identity"
        );
        self.interrupt_current(chat_id, Some(generation), Some(execution_id), "stop")
    }

    fn interrupt_current(
        &self,
        chat_id: &str,
        expected_generation: Option<u64>,
        expected_execution: Option<&str>,
        intent: &str,
    ) -> Result<Value> {
        ensure!(
            matches!(intent, "stop" | "steer"),
            "invalid kernel interrupt intent"
        );
        let registry = self.registry()?;
        let mut reply = json!({
            "schema":"variant1.kernel-control.v1", "runtime_chat_id":chat_id,
            "operation":"interrupt", "status":"absent","kernel_generation":0,
        });
        let Some(session) = registry.sessions.get(chat_id) else {
            return Ok(reply);
        };
        if session.pid.is_none() {
            return Ok(reply);
        }
        reply["kernel_generation"] = json!(session.generation);
        if expected_generation.is_some_and(|v| v != session.generation)
            || expected_execution.is_some_and(|expected| {
                session
                    .interrupt
                    .as_ref()
                    .is_none_or(|(id, _)| id != expected)
            })
        {
            reply["status"] = json!("stale");
        } else if let Some((id, control)) = &session.interrupt {
            let level = if intent == "steer" { 1 } else { 2 };
            control.send_modify(|current| *current = (*current).max(level));
            let hard = *control.borrow() == 2;
            reply["intent"] = json!(if hard { "stop" } else { "steer" });
            reply["hard_kill_on_grace"] = json!(hard);
            reply["execution_id"] = json!(id);
            reply["status"] = json!("requested");
        } else {
            reply["status"] = json!("idle");
        }
        Ok(reply)
    }

    pub async fn release_idle(&self, chat_id: &str, expected_generation: u64) -> Result<Value> {
        self.close_generation(chat_id, Some(expected_generation), "release")
            .await
    }

    pub async fn restart(&self, chat_id: &str, expected_generation: Option<u64>) -> Result<Value> {
        self.close_generation(chat_id, expected_generation, "restart")
            .await
    }

    async fn close_generation(
        &self,
        chat_id: &str,
        expected: Option<u64>,
        op: &str,
    ) -> Result<Value> {
        let _active = self.0.active.read().await;
        let (owned, generation) = {
            let registry = self.registry()?;
            let Some(slot) = registry.sessions.get(chat_id) else {
                return Ok(
                    json!({"schema":"variant1.kernel-control.v1","status":"absent","runtime_chat_id":chat_id,
                    "operation":op,"previous_generation":0,"next_generation":"lazy"}),
                );
            };
            ensure!(!slot.tombstone.is_cancelled(), "kernel chat tombstoned");
            (slot.worker.clone(), slot.generation)
        };
        let mut reply = json!({
            "schema":"variant1.kernel-control.v1","operation":op,"runtime_chat_id":chat_id,
            "previous_generation":generation, "next_generation":generation, "status":"stale",
        });
        if expected.is_some_and(|expected| expected != generation) {
            return Ok(reply);
        }
        let mut worker = if expected.is_some() {
            let Ok(guard) = owned.try_lock() else {
                reply["status"] = json!("busy");
                return Ok(reply);
            };
            guard
        } else {
            self.interrupt(chat_id, Some(generation), "stop")?;
            owned.lock().await
        };
        {
            let mut registry = self.registry()?;
            let slot = registry
                .sessions
                .get_mut(chat_id)
                .context("kernel chat missing")?;
            if generation != slot.generation {
                return Ok(reply);
            }
            if worker.is_none() {
                reply["status"] = json!("absent");
                return Ok(reply);
            }
        }
        let active = worker.as_mut().context("kernel disappeared")?;
        let reason = if op == "restart" {
            "operator_restart"
        } else {
            "operator_release"
        };
        reply["checkpoint"] = active.checkpoint(&self.ledger()?, reason, false).await?;
        if active.live()
            && (reply["checkpoint"]["status"] == "failed"
                || reply["checkpoint"]["persistence"]["status"] == "failed")
        {
            reply["status"] = json!("checkpoint_failed");
            return Ok(reply);
        }
        {
            let mut registry = self.registry()?;
            let slot = registry
                .sessions
                .get_mut(chat_id)
                .context("kernel chat missing")?;
            ensure!(slot.generation == generation, "stale kernel generation");
            slot.advance(op);
        }
        let prior = worker.take().context("kernel disappeared")?;
        prior.close(true, self.0.config.shutdown_grace).await?;
        reply["status"] = json!("closed");
        reply["next_generation"] = json!("lazy");
        Ok(reply)
    }

    pub(crate) fn catalog_generation(&self, chat: &str) -> Result<u64> {
        let registry = self.registry()?;
        ensure!(!*self.0.stop.borrow(), "kernel manager is closing");
        if let Some(slot) = registry.sessions.get(chat) {
            ensure!(!slot.tombstone.is_cancelled(), "kernel chat tombstoned");
            return Ok(slot.generation);
        }
        registry
            .ledger
            .as_ref()
            .context("kernel storage closed")?
            .next_generation(chat)
    }

    pub(crate) fn edit_idle_catalog(
        &self,
        chat: &str,
        generation: u64,
        edit: CatalogEdit,
        apply: impl FnOnce() -> Result<Value>,
    ) -> Result<Value> {
        let _active = self.0.active.try_read().context("kernel manager busy")?;
        let guard = {
            let registry = self.registry()?;
            ensure!(!*self.0.stop.borrow(), "kernel manager is closing");
            let slot = registry
                .sessions
                .get(chat)
                .context("missing kernel generation")?;
            ensure!(!slot.tombstone.is_cancelled(), "kernel chat tombstoned");
            ensure!(slot.generation == generation, "stale kernel generation");
            ensure!(
                slot.waiters.load(Ordering::Acquire) == 0 && slot.pins.load(Ordering::Acquire) == 0,
                "kernel busy"
            );
            slot.worker
                .clone()
                .try_lock_owned()
                .context("kernel busy")?
        };
        if let Some(worker) = guard.as_ref() {
            ensure!(
                matches!(edit, CatalogEdit::Reset),
                "release the chat kernel before changing the catalog"
            );
            ensure!(worker.live(), "kernel exited before catalog reset");
        }
        apply()
    }

    pub async fn namespace(&self, chat_id: &str, limit: usize) -> Result<Value> {
        let _active = self.0.active.read().await;
        let owned = {
            let registry = self.registry()?;
            registry
                .sessions
                .get(chat_id)
                .filter(|s| !s.tombstone.is_cancelled())
                .map(|s| s.worker.clone())
        };
        let Some(owned) = owned else {
            return Ok(json!({"state":"absent","names":[]}));
        };
        let Ok(mut guard) = owned.try_lock() else {
            return Ok(json!({"state":"busy","names":[]}));
        };
        let Some(worker) = guard.as_mut() else {
            return Ok(json!({"state":"absent","names":[]}));
        };
        let mut result = timeout(
            self.0.config.boot_timeout,
            worker.control("list_names", json!({"limit":limit.clamp(1,500)})),
        )
        .await??;
        let limit = limit.clamp(1, 500);
        let data = worker
            .capsule_call(
                "capsule_inspect",
                json!({"limit":limit,"limits":super::capsules::worker_limits()}),
            )
            .await?;
        ensure!(
            data["schema"] == "variant1.kernel-namespace-worker.v1",
            "namespace_worker_schema_unsupported"
        );
        let text = |value: &Value| {
            value
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(512)
                .collect::<String>()
        };
        let values:Vec<_>=data["values"].as_array().context("missing namespace rows")?.iter().take(limit)
            .map(|v|json!({"name":text(&v["name"]),"type":text(&v["type"]),"serializer":text(&v["serializer"]),
            "bytes":v["bytes"].as_u64(),"size_known_without_serialization":v["size_known_without_serialization"]==true,"sha256":text(&v["sha256"])})).collect();
        let excluded:Vec<_>=data["excluded"].as_array().context("missing namespace exclusions")?.iter().take(limit-values.len())
            .map(|v|json!({"name":text(&v["name"]),"type":text(&v["type"]),"reason":text(&v["reason"])})).collect();
        let generation = worker.context.generation;
        Ok(
            json!({"schema":"variant1.kernel-namespace-view.v1","runtime_chat_id":chat_id,"state":"ready",
            "generation":generation,"kernel_generation":generation,"workspace_fingerprint":worker.monitor.fingerprint(),
            "names":result["names"].take(),"omitted":result["omitted"].as_u64().unwrap_or_default(),
            "inspection_mode":"metadata_only","values":values,"excluded":excluded,"truncated":data["truncated"]==true}),
        )
    }
}

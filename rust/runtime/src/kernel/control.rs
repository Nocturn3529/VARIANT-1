use super::{KernelManager, Value};
use anyhow::{ensure, Context, Result};
use serde_json::json;
use tokio::time::timeout;

impl KernelManager {
    pub fn history(
        &self,
        chat_id: &str,
        after_sequence: u64,
        limit: usize,
        tail: Option<usize>,
        labels: bool,
    ) -> Result<Value> {
        let storage = self
            .registry()?
            .ledger
            .as_ref()
            .context("kernel storage closed")?
            .clone();
        storage.history(chat_id, after_sequence, limit, tail, labels)
    }

    pub fn interrupt(
        &self,
        chat_id: &str,
        expected_generation: Option<u64>,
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
        if expected_generation.is_some_and(|v| v != session.generation) {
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
            slot.generation += 1;
            slot.workspace = None;
            slot.pid = None;
        }
        let prior = worker.take().context("kernel disappeared")?;
        prior.close(true, self.0.config.shutdown_grace).await?;
        reply["status"] = json!("closed");
        reply["next_generation"] = json!("lazy");
        Ok(reply)
    }

    pub async fn namespace(&self, chat_id: &str, limit: usize) -> Result<Value> {
        let _active = self.0.active.read().await;
        let owned = {
            let registry = self.registry()?;
            registry.sessions.get(chat_id).map(|s| s.worker.clone())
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
        result["state"] = json!("ready");
        result["generation"] = json!(self.generation(chat_id)?);
        Ok(result)
    }
}

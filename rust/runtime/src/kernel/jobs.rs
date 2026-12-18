use super::{resources, KernelManager};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use tokio::task::spawn_blocking;

pub const KERNEL_JOBS: [&str; 2] = ["kernel.checkpoint.v1", "kernel.restart.v1"];

impl KernelManager {
    pub async fn control_job(&self, job: &Value) -> Result<Value> {
        let manifest = &job["input_manifest"];
        let chat = job["scope"]["chat_id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.trim() == *s)
            .context("missing kernel chat")?;
        let generation = job["scope"]["kernel_generation"]
            .as_u64()
            .filter(|v| *v > 0)
            .context("missing kernel generation")?;
        let kind = job["kind"]
            .as_str()
            .filter(|kind| KERNEL_JOBS.contains(kind))
            .context("unsupported kernel job")?;
        let reason = manifest["reason"].as_str().context("missing boundary")?;
        let generation_matches = match manifest.get("kernel_generation") {
            Some(value) => value.as_u64() == Some(generation),
            None => {
                manifest.as_object().is_some_and(|fields| fields.len() == 3)
                    && !reason.is_empty()
                    && reason.chars().count() <= 512
                    && job["max_attempts"] == 120
                    && job["retry_policy"] == json!({"base_delay_s":0.25,"max_delay_s":2.0})
            }
        };
        ensure!(
            job["owner"]["kind"] == "chat"
                && job["owner"]["id"] == chat
                && manifest["runtime_chat_id"] == chat
                && manifest["requires_idle_kernel"] == true
                && generation_matches,
            "invalid kernel job scope"
        );
        {
            let lease = &job["lease"];
            ensure!(
                job["status"] == "running"
                    && job["attempt"] == 1
                    && job["cancel_requested"] == false
                    && lease["epoch"].as_u64().is_some_and(|v| v > 0)
                    && lease["owner"]
                        .as_str()
                        .is_some_and(|s| !s.trim().is_empty())
                    && lease["expires_at"]
                        .as_f64()
                        .is_some_and(|v| v > resources::now()),
                "invalid kernel control lease"
            );
        }
        let _active = self.0.active.read().await;
        ensure!(!*self.0.stop.borrow(), "kernel manager is closing");
        let ledger = self.ledger()?;
        let (idle, current_generation) = {
            let registry = self.registry()?;
            let current = registry.sessions.get(chat);
            let current_generation = current
                .filter(|s| s.pid.is_some())
                .map_or(0, |s| s.generation);
            let session = current.filter(|s| s.generation == generation);
            if let Some(session) = session {
                if session.waiters.load(Ordering::Acquire) > 0 {
                    return Ok(json!({"status":"busy"}));
                }
                let Ok(guard) = session.worker.clone().try_lock_owned() else {
                    return Ok(json!({"status":"busy"}));
                };
                let alive = guard.as_ref().is_some_and(|w| w.live());
                (Some(guard), if alive { generation } else { 0 })
            } else {
                (None, current_generation)
            }
        };
        let mut result = if let Some(mut guard) =
            idle.filter(|g| g.as_ref().is_some_and(|w| w.live()))
        {
            let restart = kind == KERNEL_JOBS[1];
            let worker = guard.as_mut().context("kernel disappeared")?;
            let saved = worker
                .checkpoint(
                    &ledger,
                    if restart { "operator_restart" } else { reason },
                    !restart,
                )
                .await?;
            if !worker.live() || restart {
                if worker.live()
                    && (saved["status"] == "failed" || saved["persistence"]["status"] == "failed")
                {
                    json!({"runtime_chat_id":chat,"kernel_generation":generation,"status":"checkpoint_failed","checkpoint":saved})
                } else {
                    let worker = guard.take().context("kernel disappeared")?;
                    self.registry()?
                        .sessions
                        .get_mut(chat)
                        .context("kernel chat missing")?
                        .advance(if restart {
                            "restart"
                        } else {
                            "checkpoint_disconnected"
                        });
                    worker.close(restart, self.0.config.shutdown_grace).await?;
                    if restart {
                        json!({"runtime_chat_id":chat,"status":"closed","operation":"restart","previous_generation":generation,"next_generation":"lazy","checkpoint":saved})
                    } else {
                        saved
                    }
                }
            } else {
                saved
            }
        } else {
            json!({"status":"superseded","runtime_chat_id":chat,"kernel_generation":generation,"expected_generation":generation,"current_generation":current_generation})
        };
        let phase = if result["status"] == "superseded" {
            "superseded"
        } else {
            "complete"
        };
        let content = result.clone();
        let chat = chat.to_owned();
        let reference = spawn_blocking(move || {
            ledger
                .artifacts
                .put_json(&content, "kernel_control_result", &chat)
        })
        .await??;
        result["phase"] = phase.into();
        Ok(json!({"status":phase,"result_ref":reference,"progress":result}))
    }
}

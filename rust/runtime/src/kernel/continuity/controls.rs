use super::*;
use std::path::Path;
use tokio::sync::OwnedMutexGuard;

#[derive(Clone)]
pub struct KernelTarget(pub(crate) CellRequest);

impl KernelTarget {
    pub fn new(chat: &str, generation: u64, cwd: &Path, namespace: Value) -> Self {
        Self(CellRequest {
            chat_id: chat.to_owned(),
            generation,
            cwd: cwd.to_owned(),
            namespace,
            run_id: String::new(),
            outer_tool_call_id: String::new(),
            execution_id: String::new(),
            code: String::new(),
            timeout: None,
        })
    }

    pub fn generation(&self) -> u64 {
        self.0.generation
    }
}

impl KernelManager {
    pub fn continuity_status(&self, chat: &str) -> Result<Value> {
        let ledger = self.ledger()?;
        ledger.check_open(chat)?;
        let store = ledger.capsules()?;
        let mut status = store.continuity_status(chat)?;
        if let Some(recovery) =
            store.legacy_recovery(&ledger.root, chat, &status["latest_checkpoint"], None)?
        {
            status["legacy_recovery"] = recovery;
        }
        Ok(status)
    }

    pub fn continuity_for_review(&self, chat: &str, owner: &str) -> Result<Value> {
        let mut status = self.continuity_status(chat)?;
        if status["policy"]["override"]["reason"] != "continuity_policy_unverified_change" {
            return Ok(status);
        }
        let kernel = self.status(chat)?;
        if matches!(kernel["state"].as_str(), Some("absent" | "ready"))
            && kernel["queued_cells"].as_u64().unwrap_or_default() == 0
        {
            let ledger = self.ledger()?;
            ledger.check_open(chat)?;
            let generation = kernel["generation"]
                .as_u64()
                .context("stale kernel generation")?;
            if let Some(review) =
                ledger
                    .capsules()?
                    .policy_review(chat, owner, generation, &status["policy"])?
            {
                status["policy"]["recovery"] = review;
            }
        }
        Ok(status)
    }

    pub fn configure_continuity(&self, chat: &str, options: &Value) -> Result<Value> {
        self.configure_continuity_checked(chat, options, None)
    }

    pub fn configure_continuity_checked(
        &self,
        chat: &str,
        options: &Value,
        revision: Option<u64>,
    ) -> Result<Value> {
        let ledger = self.ledger()?;
        ledger.check_open(chat)?;
        ledger
            .capsules()?
            .configure_checked(chat, options, revision)
    }

    pub fn reset_unverified_continuity(
        &self,
        chat: &str,
        owner: &str,
        generation: u64,
        revision: u64,
        proof: &str,
    ) -> Result<Value> {
        let registry = self.registry()?;
        let ledger = registry.ledger.as_ref().context("kernel storage closed")?;
        ledger.check_open(chat)?;
        let session = registry.sessions.get(chat);
        let worker = session
            .map(|s| {
                ensure!(
                    !s.tombstone.is_cancelled()
                        && s.waiters.load(std::sync::atomic::Ordering::Acquire) == 0,
                    "kernel_busy"
                );
                s.worker
                    .try_lock()
                    .map_err(|_| anyhow::anyhow!("kernel_busy"))
            })
            .transpose()?;
        let live = worker
            .as_deref()
            .and_then(Option::as_ref)
            .is_some_and(Worker::live);
        let actual = session.filter(|_| live).map_or(0, |s| s.generation);
        ensure!(generation == actual, "stale kernel generation");
        ledger
            .capsules()?
            .reset_unverified(chat, owner, generation, revision, proof)
    }

    pub fn inspect_capsule(&self, target: &KernelTarget, reference: &str) -> Result<Value> {
        target.0.control_binding()?;
        let ctx = target.0.capsule_context(&self.0.config)?;
        let ledger = self.ledger()?;
        ledger.check_open(&ctx.chat_id)?;
        ledger.capsules()?.inspect(&ctx, reference)
    }

    fn idle_control(&self, chat: &str, generation: u64) -> Result<OwnedMutexGuard<Option<Worker>>> {
        ensure!(
            self.generation(chat)? == generation,
            "stale kernel generation"
        );
        self.ledger()?.check_legacy_generation(chat, generation)?;
        let registry = self.registry()?;
        let slot = registry.sessions.get(chat).context("kernel chat missing")?;
        ensure!(!slot.tombstone.is_cancelled(), "kernel chat tombstoned");
        ensure!(slot.generation == generation, "stale kernel generation");
        slot.worker
            .clone()
            .try_lock_owned()
            .map_err(|_| anyhow::anyhow!("kernel_busy"))
    }

    pub async fn checkpoint(
        &self,
        chat: &str,
        expected_generation: u64,
        reason: &str,
    ) -> Result<Value> {
        ensure!(
            !reason.trim().is_empty() && reason.len() <= 256,
            "invalid checkpoint reason"
        );
        self.capture_idle(chat, expected_generation, Some(reason.to_owned()))
            .await
    }

    pub async fn create_capsule(&self, chat: &str, expected_generation: u64) -> Result<Value> {
        self.capture_idle(chat, expected_generation, None).await
    }

    async fn capture_idle(
        &self,
        chat: &str,
        generation: u64,
        reason: Option<String>,
    ) -> Result<Value> {
        let manager = self.clone();
        let chat = chat.to_owned();
        tokio::spawn(async move {
            let _active = manager.0.active.read().await;
            manager.capture_locked(chat, generation, reason).await
        })
        .await?
    }

    async fn capture_locked(
        &self,
        chat: String,
        generation: u64,
        reason: Option<String>,
    ) -> Result<Value> {
        let ledger = self.ledger()?;
        let mut slot = self.idle_control(&chat, generation)?;
        let Some(worker) = slot.as_mut() else {
            let boundary = reason.context("kernel_not_live")?;
            return work(&ledger,move|store|store.save_checkpoint(&json!({
                    "runtime_chat_id":chat,"kernel_generation":0,"boundary":boundary,"status":"failed",
                    "reason":"kernel_not_live","capsule_ref":null
                }))).await;
        };
        let result = if let Some(reason) = reason {
            worker.checkpoint(&ledger, &reason, true).await
        } else {
            worker.capture(&ledger).await
        };
        if !worker.live() {
            let worker = slot.take().context("kernel disappeared")?;
            self.registry()?
                .sessions
                .get_mut(&chat)
                .context("kernel chat missing")?
                .advance("checkpoint_disconnected");
            worker.close(false, self.0.config.shutdown_grace).await?;
        }
        result
    }

    pub async fn restore_capsule(
        &self,
        target: KernelTarget,
        reference: &str,
        require_compatible: bool,
    ) -> Result<Value> {
        self.apply_capsule(
            target,
            reference.to_owned(),
            Restore::Explicit(require_compatible),
        )
        .await
    }

    pub async fn fork_capsule(
        &self,
        source_chat: &str,
        target: KernelTarget,
        reference: &str,
    ) -> Result<Value> {
        ensure!(
            source_chat != target.0.chat_id,
            "capsule_fork_target_invalid"
        );
        self.apply_capsule(
            target,
            reference.to_owned(),
            Restore::Fork(source_chat.to_owned(), reference.is_empty()),
        )
        .await
    }

    async fn apply_capsule(
        &self,
        target: KernelTarget,
        reference: String,
        mode: Restore,
    ) -> Result<Value> {
        let manager = self.clone();
        tokio::spawn(async move {
            let _active = manager.0.active.read().await;
            let req = target.0;
            let binding = req.control_binding()?;
            let ledger = manager.ledger()?;
            if let Restore::Fork(source, _) = &mode {
                ledger.check_open(source)?;
            }
            let mut slot = manager.idle_control(&req.chat_id, req.generation)?;
            let fresh = slot.is_none();
            if fresh {
                manager.allow_boot()?;
            }
            if let Some(live) = slot.as_ref() {
                ensure!(
                    live.binding == binding,
                    "kernel is pinned to a different workspace or profile"
                );
            }
            let reference = if let Restore::Fork(source, true) = &mode {
                let saved = manager
                    .capture_locked(source.clone(), manager.generation(source)?, None)
                    .await?;
                saved["artifact_ref"]
                    .as_str()
                    .context("missing capsule reference")?
                    .to_owned()
            } else {
                reference
            };
            if fresh {
                let mut ctx = req.capsule_context(&manager.0.config)?;
                if let Restore::Fork(source, _) = &mode {
                    ctx.chat_id = source.clone();
                }
                let key = reference.clone();
                let root = ledger.root.clone();
                let explicit = matches!(mode, Restore::Explicit(_));
                work(&ledger, move |store| {
                    if explicit {
                        store.check_explicit_recovery(&root, &ctx.chat_id, &key)?;
                    }
                    store.inspect(&ctx, &key)
                })
                .await?;
                *slot = Some(manager.launch(&ledger, &req, binding, None).await?);
            }
            let worker = slot.as_mut().context("kernel disappeared")?;
            let result = worker.restore(&ledger, reference, mode).await;
            if !worker.live() || (fresh && result.is_err()) {
                let worker = slot.take().context("kernel disappeared")?;
                manager.advance(&req)?;
                worker.close(false, manager.0.config.shutdown_grace).await?;
            }
            result
        })
        .await?
    }
}

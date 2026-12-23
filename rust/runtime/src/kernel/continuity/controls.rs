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

    pub fn review_binding(&self) -> Result<String> {
        let namespace = &self.0.namespace;
        digest(
            &json!({"control":self.0.control_binding()?, "scope":namespace["work_scope"],
            "mount":namespace["mount_revision"],"session":namespace["session"],
            "capabilities":namespace["capabilities"],"mutation":namespace["mutation"]["authority"]}),
        )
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
        if status["latest_auto_restore"]["reason"] == "legacy_checkpoint_catalog_mismatch"
            && self.status(chat)?["state"] == "absent"
        {
            if let Some(candidate) = self.ledger()?.capsules()?.review_candidate(chat, &status)? {
                status["restore_candidate"] = candidate;
            }
        }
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

    pub fn checkpoint_review(&self, target: &KernelTarget, reference: &str) -> Result<Value> {
        target.0.control_binding()?;
        let mut ctx = target.0.legacy_review_context(&self.0.config)?;
        let ledger = self.ledger()?;
        ledger.check_open(&ctx.chat_id)?;
        ledger
            .capsules()?
            .review_legacy_checkpoint(&ledger.root, &mut ctx, reference)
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

    pub async fn restore_reviewed_checkpoint(
        &self,
        target: KernelTarget,
        reference: &str,
        binding: Value,
        expires: std::time::Instant,
        current: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Value> {
        self.apply_capsule(
            target,
            reference.to_owned(),
            Restore::Reviewed(
                binding,
                Approval {
                    expires,
                    current: Box::new(current),
                },
            ),
        )
        .await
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
            ensure!(
                fresh || !matches!(&mode, Restore::Reviewed(..)),
                "checkpoint_review_stale"
            );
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
                let mut ctx = if matches!(&mode, Restore::Reviewed(..)) {
                    req.legacy_review_context(&manager.0.config)?
                } else {
                    req.capsule_context(&manager.0.config)?
                };
                if let Restore::Fork(source, _) = &mode {
                    ctx.chat_id = source.clone();
                }
                let key = reference.clone();
                let root = ledger.root.clone();
                let explicit = matches!(mode, Restore::Explicit(_));
                let approval = match &mode {
                    Restore::Reviewed(seal, _) => Some(seal.clone()),
                    _ => None,
                };
                work(&ledger, move |store| {
                    if let Some(expected) = approval {
                        ensure!(
                            store.review_legacy_checkpoint(&root, &mut ctx, &key)? == expected,
                            "checkpoint_review_stale"
                        );
                        return Ok(());
                    }
                    if explicit {
                        store.check_explicit_recovery(&root, &ctx.chat_id, &key)?;
                    }
                    store.inspect(&ctx, &key).map(|_| ())
                })
                .await?;
                let permit = match &mode {
                    Restore::Reviewed(_, approval) => Some(approval),
                    _ => None,
                };
                *slot = Some(manager.launch(&ledger, &req, binding, None, permit).await?);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[cfg(windows)]
    #[test]
    fn python_checkpoint_review_preserves_the_exact_workspace() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("Project 東京");
        std::fs::create_dir(&root)?;
        let extended = root.canonicalize()?;
        let plain = extended.to_str().unwrap().strip_prefix(r"\\?\").unwrap();
        let missing = extended.join("unresolved");
        let workspace = json!({"workspace_roots":[extended, missing, plain]});
        assert_eq!(
            python_workspace(workspace)?["workspace_roots"],
            json!([plain, missing, plain])
        );
        Ok(())
    }

    #[tokio::test]
    async fn withdrawn_review_during_capacity_wait_preserves_the_generation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let inert = dir.path().join("not-an-executable");
        std::fs::write(&inert, [])?;
        let mut config = KernelConfig::packaged(&inert, dir.path(), "review")?;
        config.max_live_kernels = 1;
        let manager = KernelManager::open(config)?;
        let target = KernelTarget::new(
            "chat",
            manager.generation("chat")?,
            dir.path(),
            json!({"capabilities":[]}),
        );
        let ledger = manager.ledger()?;
        let current = Arc::new(AtomicBool::new(true));
        let live = current.clone();
        let approval = Approval {
            expires: std::time::Instant::now() + Duration::from_secs(30),
            current: Box::new(move || live.load(Ordering::SeqCst)),
        };
        {
            let capacity = manager.0.capacity.lock().await;
            let launch = manager.launch(
                &ledger,
                &target.0,
                target.0.control_binding()?,
                None,
                Some(&approval),
            );
            tokio::pin!(launch);
            tokio::select! {
                biased;
                _ = &mut launch => panic!("boot bypassed the capacity guard"),
                _ = tokio::task::yield_now() => (),
            }
            current.store(false, Ordering::SeqCst);
            drop(capacity);
            let error = launch.await.err().context("booted after revocation")?;
            assert_eq!(error.to_string(), "checkpoint_review_stale");
        }
        assert_eq!(
            Ledger::durable_generation(&*ledger.connection()?, "chat")?,
            (0, 0)
        );
        assert_eq!(manager.generation("chat")?, target.generation());
        drop(ledger);
        manager.shutdown().await
    }
}

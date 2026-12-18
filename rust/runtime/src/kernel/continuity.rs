mod controls;
pub use controls::KernelTarget;

use super::{
    capsules::{self, CapsuleContext, CapsuleStore},
    digest, CellRequest, KernelConfig, KernelManager, Ledger, Worker,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::{task::spawn_blocking, time::timeout};

impl Ledger {
    pub(super) fn capsules(&self) -> Result<CapsuleStore<'_>> {
        Ok(CapsuleStore::new(&self.artifacts, &self.db)?.with_defaults(
            self.checkpoint_enabled,
            self.restore_on_boot,
            self.checkpoint_reasons.as_deref(),
        ))
    }
}

async fn work<T: Send + 'static>(
    ledger: &Arc<Ledger>,
    f: impl FnOnce(CapsuleStore<'_>) -> Result<T> + Send + 'static,
) -> Result<T> {
    let ledger = ledger.clone();
    spawn_blocking(move || f(ledger.capsules()?)).await?
}

impl CellRequest {
    pub(super) fn capsule_context(&self, config: &KernelConfig) -> Result<CapsuleContext> {
        self.context_for_workspace(config, self.workspace()?)
    }

    fn legacy_review_context(&self, config: &KernelConfig) -> Result<CapsuleContext> {
        let workspace = self.workspace()?;
        #[cfg(windows)]
        let workspace = python_workspace(workspace)?;
        self.context_for_workspace(config, workspace)
    }

    fn context_for_workspace(
        &self,
        config: &KernelConfig,
        workspace: Value,
    ) -> Result<CapsuleContext> {
        let profile = super::worker::profile(&config.profile)?;
        let environment_digest = match self.namespace["session"]["environment_digest"]
            .as_str()
            .filter(|s| !s.is_empty())
        {
            Some(value) => value.to_owned(),
            None => digest(
                &json!({"system":std::env::consts::OS,"arch":std::env::consts::ARCH,
                "profile":profile["digest"],"host":env!("CARGO_PKG_VERSION")}),
            )?,
        };
        Ok(CapsuleContext {
            chat_id: self.chat_id.clone(),
            generation: self.generation,
            profile_id: config.profile.clone(),
            environment_digest,
            catalog_release_id: self.namespace["catalog_release_id"]
                .as_str()
                .unwrap_or("")
                .to_owned(),
            workspace_digest: digest(
                &json!({"schema":"variant1.kernel-workspace-context.v1","roots":workspace["workspace_roots"]}),
            )?,
        })
    }
}

#[cfg(windows)]
fn python_workspace(mut workspace: Value) -> Result<Value> {
    for root in workspace["workspace_roots"]
        .as_array_mut()
        .context("invalid workspace roots")?
    {
        let original = root.as_str().context("invalid workspace root")?;
        let Some(tail) = original.strip_prefix(r"\\?\") else {
            continue;
        };
        let ordinary = match tail.strip_prefix(r"UNC\") {
            Some(unc) => format!(r"\\{unc}"),
            None if matches!(tail.as_bytes(), [letter, b':', b'\\', ..] if letter.is_ascii_alphabetic()) => {
                tail.to_owned()
            }
            None => continue,
        };
        // The Python checkpoint uses abspath. Only translate a path that round-trips exactly.
        if std::fs::canonicalize(&ordinary).is_ok_and(|p| p.as_os_str() == original) {
            *root = Value::String(ordinary);
        }
    }
    Ok(workspace)
}

pub(super) struct Approval {
    expires: std::time::Instant,
    current: Box<dyn Fn() -> bool + Send + Sync>,
}

impl Approval {
    pub(super) fn check(&self) -> Result<()> {
        ensure!(
            std::time::Instant::now() < self.expires && (self.current)(),
            "checkpoint_review_stale"
        );
        Ok(())
    }
}

enum Restore {
    Explicit(bool),
    Reviewed(Value, Approval),
    Automatic(u64, String),
    Fork(String, bool),
}

impl Worker {
    pub(super) async fn capsule_call(&mut self, kind: &str, payload: Value) -> Result<Value> {
        ensure!(self.live(), "kernel_not_live");
        self.pending_control = true;
        let id = format!("capsule-{}", super::unique()?);
        let response = timeout(self.capsule_timeout, async {
            let mut fields = json!({});
            fields["payload"] = payload;
            self.send(&id, kind, fields).await?;
            loop {
                let mut event = self.receive().await?;
                if event["type"] != "done" || event["id"] != id {
                    continue;
                }
                if event["status"] == "error" && event["error"]["code"] == "repl_control_error" {
                    self.pending_control = false;
                    anyhow::bail!(
                        "capsule_worker_error: {}",
                        crate::display::text(&event["error"]["message"], 500, false)
                    );
                }
                ensure!(
                    event["status"] == "ok" && event["result"].is_object(),
                    "capsule_protocol_error"
                );
                return Ok::<Value, anyhow::Error>(event["result"].take());
            }
        })
        .await
        .context("capsule_worker_timeout")??;
        ensure!(
            serde_json::to_vec(&response)?.len() <= capsules::MAX_WORKER_RESPONSE_BYTES,
            "capsule_response_too_large"
        );
        self.pending_control = kind == "capsule_restore";
        self.monitor.touch();
        Ok(response)
    }

    async fn capture(&mut self, ledger: &Arc<Ledger>) -> Result<Value> {
        let ctx = self.context.clone();
        let mut plan = work(ledger, move |store| store.prepare_capture(&ctx)).await?;
        let response = self
            .capsule_call("capsule_capture", plan.request.take())
            .await?;
        work(ledger, move |store| store.commit_capture(plan, &response)).await
    }

    async fn restore(
        &mut self,
        ledger: &Arc<Ledger>,
        reference: String,
        mode: Restore,
    ) -> Result<Value> {
        let mut namespace = self
            .capsule_call(
                "capsule_inspect",
                json!({"limits":capsules::worker_limits(),"limit":1}),
            )
            .await?;
        ensure!(
            namespace["schema"] == "variant1.kernel-namespace-worker.v1",
            "namespace_worker_schema_unsupported"
        );
        let registry = namespace["serializer_registry"].take();
        let mut ctx = self.context.clone();
        let version = self.python_version.clone();
        let mut plan = work(ledger, move |store| match mode {
            Restore::Fork(source, created) => {
                store.prepare_fork(&source, &ctx, &reference, &registry, created)
            }
            Restore::Explicit(require) => {
                store.prepare_restore(&ctx, &reference, &registry, require)
            }
            Restore::Reviewed(seal, approval) => {
                ctx.workspace_digest = seal["workspace_digest"]
                    .as_str()
                    .context("checkpoint_review_stale")?
                    .to_owned();
                let plan = store.prepare_restore(&ctx, &reference, &registry, true)?;
                store.require_current_cursor(&plan)?;
                ensure!((approval.current)(), "checkpoint_review_stale");
                Ok(plan)
            }
            Restore::Automatic(previous, environment) => {
                ctx.environment_digest = environment;
                let plan = store.prepare_restore(&ctx, &reference, &registry, true)?;
                ensure!(
                    previous > 0 && previous < ctx.generation && plan.origin_generation == previous,
                    "auto_restore_generation_fence"
                );
                ensure!(
                    plan.compatibility["compatible"] == true,
                    "auto_restore_exact_compatibility_required"
                );
                plan.require_identity(&version)?;
                store.require_current_cursor(&plan)?;
                Ok(plan)
            }
        })
        .await?;
        let response = match self
            .capsule_call("capsule_restore", plan.request.take())
            .await
        {
            Err(e) if self.pending_control => {
                return Err(e.context("capsule_restore_unknown_effect"))
            }
            other => other?,
        };
        let result = work(ledger, move |store| store.complete_restore(plan, &response))
            .await
            .context("capsule_restore_unknown_effect")?;
        self.pending_control = false;
        Ok(result)
    }

    pub(super) async fn auto_restore(&mut self, ledger: &Arc<Ledger>) -> Result<()> {
        let chat = self.context.chat_id.clone();
        let root = ledger.root.clone();
        let mut ctx = self.context.clone();
        let version = self
            .implicit_environment
            .then(|| self.python_version.clone());
        let restore = work(ledger, move |store| {
            let policy = store.policy(&chat)?;
            let enabled = policy["effective"]["checkpoint_enabled"] == true
                && policy["effective"]["restore_on_boot"] == true;
            if !enabled {
                return Ok(None);
            }
            let checkpoint = store.latest_checkpoint(&chat)?;
            let recovery = store.legacy_recovery(
                &root,
                &chat,
                checkpoint.as_ref().unwrap_or(&Value::Null),
                Some((&mut ctx, version.as_deref())),
            )?;
            Ok(Some((checkpoint, recovery, ctx.environment_digest)))
        })
        .await?;
        let Some((checkpoint, recovery, environment)) = restore else {
            return Ok(());
        };
        let mut outcome = json!({"runtime_chat_id":self.context.chat_id,"kernel_generation":self.context.generation,
            "status":"skipped","reason":"checkpoint_absent","capsule_ref":null});
        if let Some(item) = &checkpoint {
            outcome["checkpoint_evidence_ref"] = item["evidence_ref"].clone();
        }
        if let Some(recovery) = recovery {
            let reason = recovery["reason"].as_str().unwrap_or_default().to_owned();
            outcome["status"] = "failed".into();
            outcome["reason"] = reason.clone().into();
            outcome["legacy_recovery"] = recovery;
            work(ledger, move |store| store.save_auto_restore(&outcome)).await?;
            return Err(capsules::LegacyRestoreBlocked(reason).into());
        }
        if let Some(checkpoint) = checkpoint {
            let status = checkpoint["status"].as_str().unwrap_or("invalid");
            if status != "captured" {
                outcome["reason"] = format!("checkpoint_{status}").into();
                outcome["checkpoint_reason"] = checkpoint["reason"].clone();
            } else {
                let reference = checkpoint["capsule_ref"]
                    .as_str()
                    .context("invalid_checkpoint")?
                    .to_owned();
                outcome["capsule_ref"] = reference.clone().into();
                outcome["reason"] = "".into();
                let previous = checkpoint["kernel_generation"]
                    .as_u64()
                    .context("invalid_checkpoint")?;
                match self
                    .restore(ledger, reference, Restore::Automatic(previous, environment))
                    .await
                {
                    Err(error) => {
                        outcome["status"] = "failed".into();
                        outcome["reason"] = error
                            .to_string()
                            .chars()
                            .take(500)
                            .collect::<String>()
                            .into();
                        work(ledger, move |store| store.save_auto_restore(&outcome)).await?;
                        return Err(error.context("automatic restore failed before cell admission"));
                    }
                    Ok(result) => {
                        outcome["status"] = if result["lineage"]["persisted"] == true {
                            "restored"
                        } else {
                            "restored_with_warning"
                        }
                        .into();
                        for key in [
                            "restored_names",
                            "removed_names",
                            "lineage",
                            "compatibility",
                        ] {
                            outcome[key] = result[key].clone();
                        }
                    }
                }
            }
        }
        let receipt = work(ledger, move |store| store.save_auto_restore(&outcome)).await?;
        ensure!(
            receipt["persistence"]["status"] != "failed",
            "auto_restore_receipt_write_failed"
        );
        Ok(())
    }

    pub(super) async fn checkpoint(
        &mut self,
        ledger: &Arc<Ledger>,
        reason: &str,
        force: bool,
    ) -> Result<Value> {
        ledger.check_legacy_generation(&self.context.chat_id, self.context.generation)?;
        let mut outcome = json!({"runtime_chat_id":self.context.chat_id,"kernel_generation":self.context.generation,
            "boundary":reason,"status":"skipped","reason":"policy_disabled","capsule_ref":null});
        let chat = self.context.chat_id.clone();
        let enabled = if force {
            true
        } else {
            let policy = work(ledger, move |store| store.policy(&chat)).await?;
            let effective = &policy["effective"];
            if !effective["reasons"]
                .as_array()
                .is_some_and(|reasons| reasons.iter().any(|r| r == reason))
            {
                outcome["status"] = "not_requested".into();
                outcome["reason"] = "boundary_not_configured".into();
                false
            } else {
                effective["checkpoint_enabled"] == true
            }
        };
        if enabled {
            match self.capture(ledger).await {
                Ok(manifest) => {
                    outcome["status"] = "captured".into();
                    outcome["reason"] = "".into();
                    outcome["capsule_ref"] = manifest["artifact_ref"].clone();
                    outcome["values"] = manifest["values"].as_array().map_or(0, Vec::len).into();
                    outcome["excluded_values"] = manifest["excluded_values"]
                        .as_array()
                        .map_or(0, Vec::len)
                        .into();
                }
                Err(e) => {
                    outcome["status"] = "failed".into();
                    outcome["reason"] = e.to_string().chars().take(500).collect::<String>().into();
                }
            }
        }
        ledger.check_legacy_generation(&self.context.chat_id, self.context.generation)?;
        work(ledger, move |store| store.save_checkpoint(&outcome)).await
    }

    pub(super) async fn retire_with_checkpoint(
        mut self,
        ledger: &Arc<Ledger>,
        reason: &str,
        grace: Duration,
    ) -> Result<()> {
        let saved = self.checkpoint(ledger, reason, false).await;
        self.close(true, grace).await?;
        saved?;
        Ok(())
    }
}

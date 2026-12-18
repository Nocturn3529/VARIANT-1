use super::*;
use std::sync::Weak;
use std::time::{Duration, Instant};

pub(in crate::native) struct RestoreReview {
    scope: Weak<()>,
    id: String,
    expires: Instant,
    binding: Value,
}

const STALE: &str = "checkpoint_review_stale";
const TTL: Duration = Duration::from_secs(30);

impl RestoreReview {
    fn matches(&self, id: &Value) -> bool {
        self.scope.strong_count() > 0
            && id.as_str() == Some(self.id.as_str())
            && Instant::now() < self.expires
    }

    fn preview(&self) -> Value {
        let seal = &self.binding["seal"];
        json!({"schema":"variant1.checkpoint-restore-review.v1","review_id":self.id,
            "chat_id":seal["chat_id"],"reason":seal["reason"],"capsule_ref":seal["capsule_ref"],
            "checkpoint_generation":seal["checkpoint_generation"],"generation":0,
            "target_generation":seal["target_generation"],"values":seal["values"],
            "excluded_values":seal["excluded_values"],"source_catalog_release_id":seal["source_catalog_release_id"],
            "target_catalog_release_id":seal["target_catalog_release_id"],
            "mount_revision":self.binding["mount_revision"],"workspace_revision":self.binding["workspace_revision"],
            "expires_in_ms":TTL.as_millis()})
    }

    fn receipt(&self, result: Value) -> Result<Value> {
        let seal = &self.binding["seal"];
        let restored = result["restored_names"]
            .as_array()
            .context("capsule_restore_unknown_effect")?
            .len();
        let skipped = result["skipped_names"]
            .as_array()
            .context("capsule_restore_unknown_effect")?
            .len();
        ensure!(
            result["namespace_reinstalled"] == true
                && result["kernel_generation"] == seal["target_generation"]
                && result["capsule_ref"] == seal["capsule_ref"]
                && seal["values"] == restored + skipped
                && result["lineage"]["persisted"].is_boolean(),
            "capsule_restore_unknown_effect"
        );
        Ok(
            json!({"schema":"variant1.checkpoint-restore.v1","chat_id":seal["chat_id"],
            "capsule_ref":seal["capsule_ref"],"kernel_generation":seal["target_generation"],
            "restored_count":restored,"skipped_count":skipped,"lineage_persisted":result["lineage"]["persisted"]}),
        )
    }
}

impl Native {
    pub(super) async fn dispatch_continuity(
        self: &Arc<Self>,
        peer: &mut Peer,
        operation: &'static str,
        msg: &Value,
    ) -> Result<Value> {
        let prior = if operation == "continuity.get" {
            None
        } else {
            peer.restore_review.take()
        };
        let command = Command::parse(operation, peer, msg)?;
        if msg.get("for_recovery").is_none() && msg.get("review_id").is_none() {
            return self.admit_continuity(peer, command).await;
        }
        let owner = command.owner.as_ref().context("invalid_chat_scope")?;
        ensure!(
            command.generation == Some(0) && !owner.out.is_closed(),
            "{STALE}"
        );
        let prior = if operation == "capsule.inspect" {
            ensure!(msg["for_recovery"] == true, "invalid_kernel_command");
            None
        } else {
            ensure!(
                msg["require_compatible"] == true
                    && prior.as_ref().is_some_and(|r| r.matches(&msg["review_id"])),
                "{STALE}"
            );
            prior
        };
        let chat = command.chat.clone();
        let admission = Admission::reserve(self, &chat, peer, "")
            .map_err(|_| anyhow::anyhow!("kernel_busy"))?;
        self.check_continuity(&command).await?;
        ensure!(self.interactive_chat(&chat).await, "invalid_chat_scope");
        fence(&self.kernels.status(&chat)?, Some(0))?;
        let home = self.home.clone();
        let session = chat.clone();
        let ((cwd, namespace), head) = self
            .db(move |store| {
                Ok((
                    super::super::execution::workspace(&store, &session, &home)?,
                    store.head(&session)?.head_node_id,
                ))
            })
            .await
            .context("kernel_workspace_unavailable")?;
        let owner_id = owner.id.clone();
        let reference = command.reference.clone();
        let tools = self.tools.clone();
        let manager = self.kernels.clone();
        let (target, binding) = spawn_blocking(move || {
            let catalog = tools.catalog_status(&chat)?;
            ensure!(catalog["source"] == "native" && catalog["rebase_required"] == false
                && catalog["current_catalog_release_id"] == catalog["catalog_release_id"]
                && catalog["mount_revision"].is_u64()
                && namespace["work_scope"]["workspace_revision"].is_u64(), "{STALE}");
            let target = tools.capsule_target(&chat,&cwd,&namespace)?;
            ensure!(catalog["control_generation"] == target.generation(), "{STALE}");
            let seal = manager.checkpoint_review(&target, &reference)?;
            ensure!(seal["target_catalog_release_id"] == catalog["catalog_release_id"], "{STALE}");
            let binding = json!({"seal":seal,"owner":owner_id,"head":head,"authority":target.review_binding()?,
                "mount_revision":catalog["mount_revision"],"workspace_revision":namespace["work_scope"]["workspace_revision"]});
            Ok::<_,anyhow::Error>((target,binding))
        }).await??;
        ensure!(
            !*self.stopping.borrow() && !owner.out.is_closed(),
            "kernel_control_interrupted"
        );
        fence(&self.kernels.status(&command.chat)?, Some(0))?;
        if let Some(review) = prior {
            ensure!(
                review.matches(&msg["review_id"]) && review.binding == binding,
                "{STALE}"
            );
            let manager = self.kernels.clone();
            let stopping = self.stopping.clone();
            let out = owner.out.clone();
            let until = review.expires;
            return tokio::spawn(async move {
                let _lease = admission;
                let result = manager
                    .restore_reviewed_checkpoint(
                        target,
                        &command.reference,
                        binding["seal"].clone(),
                        until,
                        move || !*stopping.borrow() && !out.is_closed(),
                    )
                    .await?;
                review.receipt(result)
            })
            .await
            .context("kernel_control_interrupted")?;
        }
        let review = RestoreReview {
            scope: self.review_scope(&command.chat, &peer.id).context(STALE)?,
            id: crate::secret()?,
            expires: Instant::now() + TTL,
            binding,
        };
        let result = json!({"review":review.preview()});
        peer.restore_review = Some(review);
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_expires_and_invalid_receipts_never_suggest_a_retry() -> Result<()> {
        let owner = Arc::new(());
        let mut review = RestoreReview {
            scope: Arc::downgrade(&owner),
            id: crate::secret()?,
            expires: Instant::now() + TTL,
            binding: json!({"seal":{"values":2,"target_generation":4,"capsule_ref":"ref"}}),
        };
        let preview = review.preview();
        assert_eq!(preview["expires_in_ms"], 30_000);
        assert!(review.matches(&preview["review_id"]));
        assert!(!review.matches(&json!("different")));
        review.expires = Instant::now();
        assert!(!review.matches(&preview["review_id"]));
        let mut result = json!({"namespace_reinstalled":true,"kernel_generation":4,"capsule_ref":"ref",
            "restored_names":["a"],"skipped_names":["b"],"lineage":{"persisted":false}});
        let receipt = review.receipt(result.clone())?;
        assert_eq!(receipt["lineage_persisted"], false);
        assert_eq!(receipt["skipped_count"], 1);
        result["skipped_names"] = json!([]);
        assert_eq!(
            reason(&review.receipt(result).unwrap_err()),
            "capsule_restore_unknown_effect"
        );
        Ok(())
    }
}

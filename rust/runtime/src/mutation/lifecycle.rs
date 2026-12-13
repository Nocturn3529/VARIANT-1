mod evidence;
mod targets;

use super::{
    contract,
    storage::{Lease, Storage},
};
use crate::{
    artifacts::ArtifactStore, bridge::Cancellation, mutation_worker::MutationWorkerClient,
};
use anyhow::{anyhow, ensure, Context, Result};
pub use evidence::signature;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio::task::spawn_blocking;

pub type Check = Arc<dyn Fn(&[Value]) -> Result<()> + Send + Sync>;

#[derive(Clone)]
pub struct Authoring {
    storage: Storage,
    worker: MutationWorkerClient,
    store: Arc<ArtifactStore>,
    descriptors: Arc<[Value]>,
}

#[derive(Debug)]
struct Failure(&'static str, &'static str);

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.0, self.1)
    }
}

impl std::error::Error for Failure {}

fn fail(code: &'static str, message: &'static str) -> anyhow::Error {
    Failure(code, message).into()
}

pub fn error_code(error: &anyhow::Error) -> &'static str {
    if let Some(failure) = error.downcast_ref::<Failure>() {
        return failure.0;
    }
    let message = error.to_string();
    let code = message.split(':').next().unwrap_or_default();
    for known in [
        "mutation_write_disabled",
        "mutation_frozen",
        "mutation_authority_changed",
        "stale_kernel_generation",
        "stale_catalog_release",
        "stale_mutation_target",
        "mount_conflict",
        "slot_already_active",
        "revision_parent_changed",
        "parent_mismatch",
        "draft_not_activatable",
        "draft_not_testable",
        "draft_not_validatable",
        "validation_failed",
        "unknown_draft",
        "stale_mutation_ref",
    ] {
        if code == known {
            return known;
        }
    }
    contract::error_code(error)
}

fn text<'a>(item: &'a Value, key: &str) -> &'a str {
    item[key].as_str().unwrap_or_default()
}

fn requested(cancel: &Cancellation) -> Result<()> {
    if cancel.is_cancelled() {
        return Err(fail("cancelled", "mutation authoring cancelled"));
    }
    Ok(())
}

impl Authoring {
    pub fn new(
        storage: Storage,
        worker: MutationWorkerClient,
        store: Arc<ArtifactStore>,
        descriptors: Vec<Value>,
    ) -> Self {
        Self {
            storage,
            worker,
            store,
            descriptors: descriptors.into(),
        }
    }

    pub fn source(&self, chat_id: &str, draft: &Value) -> Result<String> {
        let reference = text(draft, "source_ref");
        let hash = text(draft, "source_sha256");
        let invalid = || {
            fail(
                "mutation_source_invalid",
                "mutation source missing or inconsistent with the draft",
            )
        };
        if draft.get("chat_id").is_some_and(|chat| chat != chat_id)
            || hash.len() != 64
            || reference != format!("artifact://sha256/{hash}")
        {
            return Err(invalid());
        }
        let data = self
            .store
            .read_bytes_bounded(reference, chat_id, 64 * 1024)
            .map_err(|_| invalid())?;
        if format!("{:x}", Sha256::digest(&data)) != hash {
            return Err(invalid());
        }
        String::from_utf8(data).map_err(|_| invalid())
    }

    fn draft_contracts(&self, lease: &Lease, draft: &Value, overlays: &[Value]) -> Result<Value> {
        let slot_id = text(draft, "slot_id");
        let exclude = if draft["declared_kind"] == "method" {
            let slot = self.resolve_slot(lease, slot_id)?;
            format!("{}.{}", text(&slot, "alias"), text(draft, "alias"))
        } else {
            String::new()
        };
        contract::build_proxy_contracts(
            &lease.catalog_release_id,
            &self.descriptors,
            overlays,
            slot_id,
            &exclude,
            Some(&contract::hidden_dispatch()),
        )
    }

    pub fn contracts(&self, lease: &Lease, draft: &Value) -> Result<Value> {
        self.storage.check(lease, false)?;
        let overlays = self
            .storage
            .overlays(&lease.chat_id, Some(lease.mount_revision))?;
        self.draft_contracts(lease, draft, &overlays)
    }

    fn guard(&self, lease: &Lease, cancel: &Cancellation) -> Result<()> {
        requested(cancel)?;
        self.storage.check(lease, true)
    }

    async fn propose(
        &self,
        lease: &Lease,
        action: &str,
        args: &Value,
        cancel: &Cancellation,
    ) -> Result<Value> {
        let overlays = self
            .storage
            .overlays(&lease.chat_id, Some(lease.mount_revision))?;
        let proposal = self.target(lease, action, args, &overlays)?;
        let contracts = self.draft_contracts(lease, &proposal, &overlays)?;
        let mut prepared = contract::prepare(&self.worker, &proposal, &contracts, cancel).await?;
        self.guard(lease, cancel)?;
        let owner = self.clone();
        let lease = lease.clone();
        let cancel = cancel.clone();
        spawn_blocking(move || {
            owner.guard(&lease, &cancel)?;
            prepared["source_ref"] = json!(owner.store.put_text(
                text(&prepared, "source"),
                "mutation_source",
                &lease.chat_id
            )?);
            owner.source(&lease.chat_id, &prepared)?;
            requested(&cancel)?;
            owner.storage.propose(&lease, &prepared)
        })
        .await?
    }

    async fn draft(&self, lease: &Lease, id: &str, cancel: &Cancellation) -> Result<Value> {
        let owner = self.clone();
        let lease = lease.clone();
        let cancel = cancel.clone();
        let id = id.to_owned();
        spawn_blocking(move || {
            owner.guard(&lease, &cancel)?;
            let mut draft = owner.storage.draft(&lease.chat_id, &id)?;
            ensure!(
                draft["generation"] == lease.generation,
                "stale_kernel_generation"
            );
            ensure!(
                draft["authority_revision"] == lease.revision,
                "mutation_authority_changed"
            );
            ensure!(
                draft["catalog_release_id"] == lease.catalog_release_id
                    && draft["epoch"] == lease.epoch,
                "stale_catalog_release"
            );
            let slot = owner.resolve_slot(&lease, text(&draft, "slot_id"))?;
            ensure!(
                draft["slot_id"] == slot["slot_id"]
                    && slot["position"] == draft["position"]
                    && slot["category_id"] == draft["category_id"],
                "stale_mutation_target"
            );
            draft["source"] = json!(owner.source(&lease.chat_id, &draft)?);
            owner.guard(&lease, &cancel)?;
            Ok(draft)
        })
        .await?
    }

    async fn validate(&self, lease: &Lease, draft: &Value, cancel: &Cancellation) -> Result<Value> {
        ensure!(draft["status"] == "draft", "draft_not_validatable");
        self.guard(lease, cancel)?;
        let report = contract::validate(&self.worker, text(draft, "source"), cancel).await?;
        requested(cancel)?;
        self.storage
            .validated(lease, text(draft, "draft_id"), &report)
    }

    async fn test(
        &self,
        lease: &Lease,
        draft: &Value,
        examples: Option<&Value>,
        roots: &[String],
        host: bool,
        cancel: &Cancellation,
    ) -> Result<Value> {
        ensure!(
            matches!(text(draft, "status"), "draft" | "validated" | "tested"),
            "draft_not_testable"
        );
        let overlays = self
            .storage
            .overlays(&lease.chat_id, Some(lease.mount_revision))?;
        let current = overlays
            .iter()
            .find(|item| item["slot_id"] == draft["slot_id"])
            .and_then(|item| item["slot_version"].as_u64())
            .unwrap_or(0);
        ensure!(
            draft["parent_slot_id"] == draft["slot_id"] && draft["parent_slot_version"] == current,
            "stale_mutation_target"
        );
        let contracts = self.draft_contracts(lease, draft, &overlays)?;
        self.guard(lease, cancel)?;
        let scope = Cancellation::default();
        let running = contract::test(&self.worker, draft, &contracts, examples, roots, &scope);
        tokio::pin!(running);
        let mut report = loop {
            tokio::select! {
                biased;
                _=cancel.cancelled()=>{
                    scope.cancel();
                    let _=running.await;
                    return Err(fail("cancelled","mutation tests cancelled"))
                }
                result=&mut running=>break result?,
                _=tokio::time::sleep(std::time::Duration::from_millis(100))=>{
                    if let Err(error)=self.guard(lease,cancel){
                        scope.cancel();
                        let _=running.await;
                        return Err(error)
                    }
                }
            }
        };
        self.guard(lease, cancel)?;
        if !host {
            report["authority"] = json!("model")
        }
        let dependencies = report
            .as_object_mut()
            .and_then(|m| m.remove("dependencies"))
            .context("missing mutation test dependencies")?;
        self.storage
            .tested(lease, text(draft, "draft_id"), &report, &dependencies)
    }

    async fn activate(
        &self,
        lease: &Lease,
        mut draft: Value,
        roots: &[String],
        check: Check,
        cancel: &Cancellation,
    ) -> Result<Value> {
        let id = text(&draft, "draft_id").to_owned();
        match text(&draft, "status") {
            "draft" => {
                let receipt = self.validate(lease, &draft, cancel).await?;
                ensure!(receipt["ok"] == true, "validation_failed");
                draft = self.draft(lease, &id, cancel).await?;
            }
            "validated" | "tested" => {}
            _ => {
                return Err(fail(
                    "draft_not_activatable",
                    "activation requires a pre-activation draft",
                ))
            }
        }
        ensure!(draft["validation"]["ok"] == true, "validation_failed");
        let slot = self.resolve_slot(lease, text(&draft, "slot_id"))?;
        let invocation = evidence::invocation(&slot, &draft);
        let tested = self.test(lease, &draft, None, roots, true, cancel).await?;
        let examples = evidence::examples(&tested)?;
        let lease = lease.clone();
        let cancel = cancel.clone();
        let owner = self.clone();
        spawn_blocking(move || {
            owner.guard(&lease, &cancel)?;
            owner.source(&lease.chat_id, &draft)?;
            let mut activation = owner.storage.activate(&lease, &id, move |rows| {
                requested(&cancel)?;
                check(rows)?;
                requested(&cancel)
            })?;
            activation["examples"] = examples;
            activation["invocation"] = invocation;
            activation["activated"] = json!(true);
            activation["first_call"] = json!({"status":"not_requested"});
            Ok(activation)
        })
        .await?
    }

    pub async fn execute(
        &self,
        lease: &Lease,
        action: &str,
        args: &Value,
        roots: &[String],
        check: Check,
        cancel: &Cancellation,
    ) -> Result<Value> {
        self.guard(lease, cancel)?;
        targets::validate_action(action, args)?;
        match action {
            "propose" | "propose_activate" | "synthesize" | "mutate" => {
                let proposal = self.propose(lease, action, args, cancel).await?;
                if action == "propose" {
                    return Ok(proposal);
                }
                let draft = self
                    .draft(lease, text(&proposal, "draft_id"), cancel)
                    .await?;
                self.activate(lease, draft, roots, check, cancel).await
            }
            "validate" | "test" | "activate" => {
                if let Some(expected) = args.get("expected_mount_revision").filter(|v| !v.is_null())
                {
                    ensure!(
                        expected.as_u64() == Some(lease.mount_revision),
                        "mount_conflict: stale category mount"
                    );
                }
                let id = args["draft_id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .context("unknown_draft")?;
                let draft = self.draft(lease, id, cancel).await?;
                match action {
                    "validate" => self.validate(lease, &draft, cancel).await,
                    "test" => {
                        self.test(
                            lease,
                            &draft,
                            args.get("cases").filter(|v| !v.is_null()),
                            roots,
                            false,
                            cancel,
                        )
                        .await
                    }
                    _ => self.activate(lease, draft, roots, check, cancel).await,
                }
            }
            _ => Err(anyhow!("unknown mutation authoring operation")),
        }
    }
}

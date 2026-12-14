mod review;
pub(super) use review::RestoreReview;

use super::{field, send, Admission, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::task::spawn_blocking;

struct Owner {
    id: String,
    out: tokio::sync::mpsc::Sender<Value>,
}

struct Command {
    operation: &'static str,
    chat: String,
    target: Option<String>,
    generation: Option<u64>,
    expected_revision: Option<u64>,
    reference: String,
    reason: String,
    policy: Value,
    owner: Option<Owner>,
    recovery_proof: Option<String>,
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value == value.trim()
        && value.chars().take(513).count() <= 512
        && !value.chars().any(char::is_control)
}

fn public_chat(value: &str) -> bool {
    let name = value.strip_prefix("chat:").unwrap_or(value);
    valid_id(value)
        && !name.is_empty()
        && !name.starts_with("worker:")
        && !name.starts_with("childchat_")
}

fn operation(kind: &str) -> Result<&'static str> {
    Ok(match kind {
        "kernel:continuity:get" => "continuity.get",
        "kernel:continuity:set" => "continuity.set",
        "kernel:checkpoint" => "checkpoint",
        "kernel:capsule:create" => "capsule.create",
        "kernel:capsule:inspect" => "capsule.inspect",
        "kernel:capsule:restore" => "capsule.restore",
        "kernel:capsule:fork" => "capsule.fork",
        _ => anyhow::bail!("invalid_kernel_command"),
    })
}

impl Command {
    fn parse(operation: &'static str, peer: &Peer, msg: &Value) -> Result<Self> {
        let chat = msg["chat_id"].as_str().context("invalid_chat_scope")?;
        ensure!(
            public_chat(chat)
                && peer.pinned.as_ref().is_none_or(|owner| owner == chat)
                && ["id", "session_id"]
                    .iter()
                    .all(|key| msg.get(key).is_none_or(|v| v == chat)),
            "invalid_chat_scope"
        );
        ensure!(
            msg["request_id"].as_str().is_some_and(valid_id),
            "invalid_request_id"
        );
        let allowed: &[&str] = match operation {
            "continuity.set" => &[
                "checkpoint_enabled",
                "restore_on_boot",
                "inherit_defaults",
                "expected_revision",
                "recovery_proof",
            ],
            "checkpoint" => &["reason"],
            "capsule.inspect" => &["capsule_ref", "for_recovery"],
            "capsule.restore" => &["capsule_ref", "require_compatible", "review_id"],
            "capsule.fork" => &["capsule_ref", "target_chat_id", "target_generation"],
            _ => &[],
        };
        for key in msg.as_object().context("invalid_kernel_command")?.keys() {
            ensure!(
                matches!(
                    key.as_str(),
                    "type" | "chat_id" | "id" | "session_id" | "request_id" | "generation"
                ) || allowed.contains(&key.as_str()),
                "invalid_kernel_command"
            );
        }
        let generation = msg
            .get("generation")
            .map(|n| n.as_u64().context("invalid_generation"))
            .transpose()?;
        if matches!(operation, "checkpoint" | "capsule.create") {
            ensure!(generation.is_some_and(|v| v > 0), "invalid_generation");
        } else if operation == "capsule.restore" {
            ensure!(generation.is_some(), "invalid_generation");
            ensure!(
                msg.get("require_compatible").is_none_or(|v| v == true),
                "capsule_compatibility_required"
            );
        }
        let target = if operation == "capsule.fork" {
            ensure!(peer.pinned.is_none(), "invalid_chat_scope");
            let target = msg["target_chat_id"]
                .as_str()
                .context("invalid_chat_scope")?;
            ensure!(public_chat(target), "invalid_chat_scope");
            ensure!(target != chat, "capsule_fork_target_invalid");
            if let Some(value) = msg.get("target_generation") {
                let expected = value.as_u64().context("invalid_generation")?;
                ensure!(expected == 0, "capsule_fork_target_occupied");
            }
            Some(target.to_owned())
        } else {
            None
        };
        let reference = msg["capsule_ref"].as_str().unwrap_or_default();
        if matches!(
            operation,
            "capsule.inspect" | "capsule.restore" | "capsule.fork"
        ) {
            ensure!(
                reference
                    .strip_prefix("artifact://sha256/")
                    .is_some_and(|hash| hash.len() == 64
                        && hash
                            .bytes()
                            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))),
                "invalid_capsule_ref"
            );
        }
        let reason = msg
            .get("reason")
            .map(|v| v.as_str().context("invalid_reason"))
            .transpose()?
            .unwrap_or("user_requested");
        ensure!(valid_id(reason) && reason.len() <= 256, "invalid_reason");
        let expected_revision = msg
            .get("expected_revision")
            .map(|n| n.as_u64().context("continuity_policy_invalid"))
            .transpose()?;
        let mut policy = json!({"configured_by":{"kind":"user","id":"local"}});
        for key in ["checkpoint_enabled", "restore_on_boot", "inherit_defaults"] {
            if let Some(value) = msg.get(key) {
                ensure!(value.is_boolean(), "continuity_policy_invalid");
                policy[key] = value.clone();
            }
        }
        let owner = (peer.pinned.is_none() && peer.viewed == chat).then(|| Owner {
            id: peer.id.clone(),
            out: peer.out.clone(),
        });
        let recovery_proof = if let Some(raw) = msg.get("recovery_proof") {
            ensure!(owner.is_some(), "invalid_chat_scope");
            let proof = raw
                .as_str()
                .filter(|s| valid_id(s) && s.len() <= 64)
                .context("continuity_policy_invalid")?;
            ensure!(
                expected_revision.is_some()
                    && generation.is_some()
                    && policy["checkpoint_enabled"] == false
                    && policy["restore_on_boot"] == false
                    && msg.get("inherit_defaults").is_none(),
                "continuity_policy_invalid"
            );
            Some(proof.to_owned())
        } else {
            None
        };
        Ok(Self {
            operation,
            owner,
            recovery_proof,
            chat: chat.to_owned(),
            target,
            generation,
            expected_revision,
            reference: reference.to_owned(),
            reason: reason.to_owned(),
            policy,
        })
    }
}

fn fence(state: &Value, generation: Option<u64>) -> Result<()> {
    ensure!(
        matches!(state["state"].as_str(), Some("absent" | "ready"))
            && state["queued_cells"].as_u64().unwrap_or_default() == 0,
        "kernel_busy"
    );
    ensure!(
        generation.is_none_or(|n| state["generation"].as_u64() == Some(n)),
        "kernel_generation_changed"
    );
    Ok(())
}

fn reason(error: &anyhow::Error) -> &'static str {
    let detail = error.to_string();
    if detail == "stale kernel generation" {
        return "kernel_generation_changed";
    }
    if detail == "kernel is pinned to a different workspace or profile" {
        return "kernel_restore_target_stale";
    }
    if let Some(code) = [
        "invalid_kernel_command",
        "invalid_request_id",
        "invalid_chat_scope",
        "invalid_generation",
        "invalid_reason",
        "invalid_capsule_ref",
        "kernel_busy",
        "kernel_not_live",
        "kernel_not_idle",
        "kernel_generation_changed",
        "kernel_identity_stale",
        "kernel_restore_target_stale",
        "continuity_policy_stale",
        "continuity_policy_invalid",
        "continuity_policy_empty",
        "continuity_policy_conflict",
        "continuity_policy_persistence_failed",
        "capsule_scope_denied",
        "capsule_role_invalid",
        "capsule_manifest_invalid",
        "capsule_compatibility_required",
        "checkpoint_review_required",
        "checkpoint_review_stale",
        "capsule_incompatible",
        "capsule_fork_target_invalid",
        "capsule_fork_target_occupied",
        "capsule_restore_unknown_effect",
        "capsule_capture_stale",
        "capsule_integrity_error",
        "capsule_lineage_invalid",
        "capsule_grant_failed",
        "kernel_control_interrupted",
        "kernel_workspace_unavailable",
    ]
    .into_iter()
    .find(|code| detail == *code)
    {
        return code;
    }
    "kernel_continuity_failed"
}

impl Native {
    async fn check_continuity(&self, command: &Command) -> Result<()> {
        let chat = command.chat.clone();
        let target = command.target.clone();
        let manager = self.kernels.clone();
        self.db(move |store| {
            ensure!(
                store.head(&chat).is_ok_and(|head| head.session_id == chat),
                "invalid_chat_scope"
            );
            if let Some(id) = target {
                let head = store
                    .head(&id)
                    .map_err(|_| anyhow::anyhow!("invalid_chat_scope"))?;
                ensure!(head.session_id == id, "invalid_chat_scope");
                ensure!(
                    head.head_node_id.is_empty()
                        && manager.status(&id)?["state"] == "absent"
                        && manager.history(&id, 0, 1, None, false)?["items"]
                            .as_array()
                            .is_some_and(Vec::is_empty),
                    "capsule_fork_target_occupied"
                );
                let previous = manager.continuity_status(&id)?;
                ensure!(
                    ["latest_capsule", "latest_checkpoint", "latest_auto_restore"]
                        .iter()
                        .all(|key| previous[*key].is_null()),
                    "capsule_fork_target_occupied"
                );
            }
            Ok(())
        })
        .await?;
        Ok(())
    }

    async fn apply_continuity(&self, command: Command) -> Result<Value> {
        self.check_continuity(&command).await?;
        let manager = self.kernels.clone();
        let chat = command.chat;
        ensure!(!*self.stopping.borrow(), "kernel_control_interrupted");
        if command.operation == "continuity.get" {
            return spawn_blocking(move || match command.owner {
                Some(owner) => manager.continuity_for_review(&chat, &owner.id),
                None => manager.continuity_status(&chat),
            })
            .await?;
        }
        fence(&manager.status(&chat)?, command.generation)?;
        match command.operation {
            "continuity.set" => {
                spawn_blocking(move || {
                    if let Some(proof) = command.recovery_proof {
                        let owner = command.owner.context("invalid_chat_scope")?;
                        ensure!(!owner.out.is_closed(), "kernel_control_interrupted");
                        return manager.reset_unverified_continuity(
                            &chat,
                            &owner.id,
                            command.generation.context("invalid_generation")?,
                            command
                                .expected_revision
                                .context("continuity_policy_invalid")?,
                            &proof,
                        );
                    }
                    manager.configure_continuity_checked(
                        &chat,
                        &command.policy,
                        command.expected_revision,
                    )
                })
                .await?
            }
            "checkpoint" => {
                manager
                    .checkpoint(
                        &chat,
                        command.generation.context("invalid_generation")?,
                        &command.reason,
                    )
                    .await
            }
            "capsule.create" => {
                manager
                    .create_capsule(&chat, command.generation.context("invalid_generation")?)
                    .await
            }
            _ => {
                let (cwd, namespace) = self
                    .workspace(&chat)
                    .await
                    .context("kernel_workspace_unavailable")?;
                let tools = self.tools.clone();
                let owner = chat.clone();
                let reference = command.reference;
                let (target, inspection) = spawn_blocking(move || {
                    let target = tools.capsule_target(&owner, &cwd, &namespace)?;
                    let inspection = manager.inspect_capsule(&target, &reference)?;
                    ensure!(
                        inspection["verified"] == true
                            && inspection["manifest"]["artifact_ref"] == reference,
                        "capsule_integrity_error"
                    );
                    if command.operation != "capsule.inspect" {
                        ensure!(
                            inspection["checkpoint_review_required"] == false,
                            "checkpoint_review_required"
                        );
                    }
                    Ok::<_, anyhow::Error>((target, inspection))
                })
                .await??;
                if command.operation == "capsule.inspect" {
                    return Ok(inspection);
                }
                let reference = field(&inspection["manifest"], "artifact_ref");
                ensure!(!reference.is_empty(), "capsule_manifest_invalid");
                ensure!(!*self.stopping.borrow(), "kernel_control_interrupted");
                fence(&self.kernels.status(&chat)?, command.generation)?;
                if let Some(destination) = command.target {
                    let (cwd, namespace) = self
                        .workspace(&destination)
                        .await
                        .context("kernel_workspace_unavailable")?;
                    let tools = self.tools.clone();
                    let destination_target = spawn_blocking(move || {
                        tools.capsule_target(&destination, &cwd, &namespace)
                    })
                    .await??;
                    self.kernels
                        .fork_capsule(&chat, destination_target, reference)
                        .await
                } else {
                    self.kernels.restore_capsule(target, reference, true).await
                }
            }
        }
    }

    async fn admit_continuity(self: &Arc<Self>, peer: &Peer, command: Command) -> Result<Value> {
        if command.operation == "continuity.get" {
            return self.apply_continuity(command).await;
        }
        let reserve = |id: &str| {
            Admission::reserve(self, id, peer, "").map_err(|_| anyhow::anyhow!("kernel_busy"))
        };
        let source = reserve(&command.chat)?;
        let target = command.target.as_deref().map(reserve).transpose()?;
        let native = self.clone();
        tokio::spawn(async move {
            let _leases = (source, target);
            native.apply_continuity(command).await
        })
        .await
        .context("kernel_control_interrupted")?
    }

    pub(super) async fn continuity(self: &Arc<Self>, peer: &mut Peer, msg: &Value) -> Result<()> {
        let operation = operation(field(msg, "type"))?;
        let result = self.dispatch_continuity(peer, operation, msg).await;
        let mut reply = json!({"schema":"variant1.kernel-command.v1","operation":operation,
            "request_id":field(msg,"request_id").chars().take(512).collect::<String>(),
            "chat_id":field(msg,"chat_id").chars().take(512).collect::<String>()});
        match result {
            Ok(value) => {
                reply["type"] = "kernel:accepted".into();
                reply["result"] = value;
            }
            Err(error) => {
                let code = reason(&error);
                reply["type"] = "kernel:rejected".into();
                reply["reason_code"] = code.into();
                reply["error"] = code.replace('_', " ").into();
                if matches!(
                    code,
                    "capsule_restore_unknown_effect"
                        | "continuity_policy_persistence_failed"
                        | "kernel_control_interrupted"
                        | "capsule_grant_failed"
                ) {
                    reply["may_have_applied"] = true.into();
                    reply["retryable"] = false.into();
                }
            }
        }
        send(&peer.out, reply).await
    }
}

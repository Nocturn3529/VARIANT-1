mod parked;
pub(super) use parked::Review;

use super::{field, send, Admission, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::task::spawn_blocking;

const REBASE: &str = "chat:runtime:catalog:rebase";
const RESET: &str = "chat:runtime:catalog:reset";
const INVALID: &str = "invalid_catalog_request";
const UNAVAILABLE: &str = "catalog_unavailable";
const STALE: &str = "stale_catalog";

fn token(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| {
        !s.is_empty() && s.len() <= 512 && s.trim() == *s && !s.chars().any(char::is_control)
    })
}

impl Native {
    async fn change_catalog(self: &Arc<Self>, peer: &mut Peer, msg: &Value) -> Result<Value> {
        let review = peer.parked_catalog_review.take();
        let chat = &peer.viewed;
        let kind = field(msg, "type");
        ensure!(
            matches!(kind, REBASE | RESET)
                && msg["type"] == kind
                && token(&msg["request_id"]).is_some()
                && msg["confirmed"] == true
                && msg
                    .as_object()
                    .is_some_and(|row| row.keys().all(|key| matches!(
                        key.as_str(),
                        "type"
                            | "request_id"
                            | "id"
                            | "session_id"
                            | "chat_id"
                            | "confirmed"
                            | "expected_generation"
                            | "expected_release_id"
                            | "expected_mount_revision"
                            | "expected_rebase_reason"
                            | "parked_review"
                            | "target_release_id"
                    ))),
            INVALID
        );
        ensure!(
            peer.pinned.is_none()
                && !chat.is_empty()
                && msg["id"] == *chat
                && ["chat_id", "session_id"]
                    .iter()
                    .all(|k| msg.get(*k).is_none_or(|id| id == chat))
                && self.interactive_chat(chat).await,
            "catalog_owner_required"
        );
        let generation = msg["expected_generation"]
            .as_u64()
            .filter(|n| *n > 0)
            .context(INVALID)?;
        let revision = msg["expected_mount_revision"].as_u64().context(INVALID)?;
        let prior = msg["expected_release_id"]
            .as_str()
            .filter(|s| s.is_empty() || token(&msg["expected_release_id"]).is_some())
            .context(INVALID)?
            .to_owned();
        let target = token(&msg["target_release_id"])
            .context(INVALID)?
            .to_owned();
        let rebase = kind == REBASE;
        let reason = match msg.get("expected_rebase_reason") {
            None => "stale_catalog_release",
            Some(v) if rebase => v
                .as_str()
                .filter(|r| {
                    matches!(
                        *r,
                        "stale_catalog_release"
                            | "legacy_catalog_changed"
                            | "stale_mutation_overlay"
                    )
                })
                .context(INVALID)?,
            _ => anyhow::bail!(INVALID),
        }
        .to_owned();
        let review = if let Some(proof) = msg.get("parked_review") {
            ensure!(
                rebase && msg.get("expected_rebase_reason").is_some(),
                INVALID
            );
            let review = review.context(STALE)?;
            review.check(self, peer, msg, proof)?;
            Some(review)
        } else {
            None
        };
        let admission = Admission::reserve(self, chat, peer, "")
            .map_err(|_| anyhow::anyhow!("session_busy"))?;
        let host = self.clone();
        let sid = chat.clone();
        let client = peer.out.clone();
        spawn_blocking(move || {
            let _owner = admission;
            let head = host.store.head(&sid).context(UNAVAILABLE)?;
            let view = host.tools.catalog_status(&sid).context(UNAVAILABLE)?;
            ensure!(
                view["catalog_release_id"] == prior
                    && view["current_catalog_release_id"] == target
                    && view["mount_revision"] == revision
                    && view["control_generation"] == generation,
                STALE
            );
            if rebase {
                ensure!(
                    view["rebase_required"] == true && view["exists"] == true,
                    "catalog_rebase_not_required"
                );
                ensure!(view["rebase_hint"]["reason"] == reason, STALE);
            } else {
                ensure!(
                    view["source"] == "native"
                        && prior == target
                        && view["rebase_required"] == false,
                    STALE
                );
            }
            let kernel = host.kernels.live_status(&sid).context(UNAVAILABLE)?;
            if kernel["state"] != "absent" {
                ensure!(
                    !rebase && view["idle_reset_supported"] == true,
                    "release_kernel_first"
                );
                ensure!(
                    kernel["state"] == "ready" && kernel["queued_cells"] == 0,
                    "session_busy"
                );
                ensure!(kernel["generation"] == generation, STALE);
            }
            ensure!(
                host.kernels.generation(&sid).context(UNAVAILABLE)? == generation,
                STALE
            );
            let queue = review.as_ref().map(Review::queue);
            host.work.with_inactive_goal(&sid, |goal| {
                host.ledger.with_catalog_queue(&sid, queue, || {
                    if let Some(review) = &review {
                        review.revalidate(&host, &head, &view, goal)?;
                    }
                    ensure!(
                        !client.is_closed()
                            && !*host.stopping.borrow()
                            && !host.deletions.blocked(&sid),
                        "catalog_owner_required"
                    );
                    let mut result = if rebase {
                        host.tools.catalog_rebase_checked(
                            &sid, generation, &prior, revision, &target, &reason,
                        )
                    } else {
                        host.tools.catalog_reset(&sid, generation, &prior, revision)
                    }
                    .map_err(|_| anyhow::anyhow!("catalog_change_unconfirmed"))?;
                    if let Some(review) = &review {
                        result["parked_review"] = review.preview();
                    }
                    Ok(result)
                })
            })
        })
        .await
        .context("catalog_change_unconfirmed")?
    }

    pub(super) async fn tool_catalog(self: &Arc<Self>, peer: &mut Peer, msg: &Value) -> Result<()> {
        let request = token(&msg["request_id"]).unwrap_or_default();
        let kind = field(msg, "type");
        let id = peer.viewed.clone();
        let reply = match self.change_catalog(peer, msg).await {
            Ok(result) => {
                json!({"type":format!("{kind}:done"),"id":id,"request_id":request,"result":result})
            }
            Err(error) => json!({"type":format!("{kind}:rejected"),"id":id,"request_id":request,
                "error":error.to_string(),"retryable":false,"may_have_applied":error.to_string()=="catalog_change_unconfirmed"}),
        };
        send(&peer.out, reply).await
    }
}

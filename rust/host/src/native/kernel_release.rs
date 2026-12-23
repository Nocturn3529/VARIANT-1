use super::{secret, send, Admission, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

const TTL: Duration = Duration::from_secs(30);
const STALE: &str = "kernel_release_changed";

pub(super) struct Review {
    id: String,
    request: String,
    scope: Weak<()>,
    created: Instant,
    binding: Value,
}

impl Review {
    fn matches(&self, msg: &Value, scope: &Weak<()>) -> bool {
        self.created.elapsed() < TTL
            && self.request != msg["request_id"]
            && self.id == msg["review_id"]
            && self.scope.ptr_eq(scope)
            && self.scope.strong_count() > 0
            && ["chat_id", "generation", "pid"]
                .iter()
                .all(|key| self.binding[key] == msg[key])
    }

    fn preview(&self) -> Value {
        json!({"schema":"variant1.kernel-release.v1", "review_id":self.id,
            "chat_id":self.binding["chat_id"], "generation":self.binding["generation"],
            "pid":self.binding["pid"], "history_sequence":self.binding["history_sequence"],
            "expires_in_ms":TTL.as_millis()})
    }
}

impl Native {
    async fn release_binding(&self, chat: &str, msg: &Value) -> Result<Value> {
        ensure!(
            self.interactive_chat(chat).await && !self.workers.busy(chat),
            "{STALE}"
        );
        let manager = self.kernels.clone();
        let chat = chat.to_owned();
        let generation = msg["generation"]
            .as_u64()
            .filter(|g| *g > 0)
            .context(STALE)?;
        let pid = msg["pid"].as_u64().filter(|p| *p > 1).context(STALE)?;
        self.db(move |store| {
            let head = store.head(&chat)?;
            let state = manager.status(&chat)?;
            ensure!(
                state["generation"] == generation
                    && state["pid"] == pid
                    && state["state"] == "ready"
                    && state["queued_cells"] == 0
                    && state["current_cell"].is_null(),
                "{STALE}"
            );
            Ok(json!({"chat_id":chat,"generation":generation,"pid":pid,
                "branch":head.branch_id,"node":head.head_node_id,"version":head.version,
                "history_sequence":manager.history_head(&chat)?,"policy":manager.continuity_status(&chat)?["policy"]}))
        })
        .await
    }

    async fn decide_kernel_release(
        self: &Arc<Self>,
        peer: &mut Peer,
        msg: &Value,
        confirm: bool,
    ) -> Result<Value> {
        let prior = peer.kernel_release_review.take();
        let chat = peer.viewed.as_str();
        let request = msg["request_id"].as_str().context(STALE)?;
        ensure!(
            !self.trial
                && msg["type"]
                    == if confirm {
                        "kernel:release:confirm"
                    } else {
                        "kernel:release:review"
                    }
                && peer.pinned.is_none()
                && !peer.out.is_closed()
                && !chat.is_empty()
                && msg["chat_id"] == chat
                && (1..=128).contains(&request.len())
                && request.bytes().all(|b| b.is_ascii_graphic())
                && msg
                    .as_object()
                    .is_some_and(|v| v.len() == if confirm { 7 } else { 5 }),
            "{STALE}"
        );
        let scope = self.review_scope(chat, &peer.id).context(STALE)?;
        let prior = if confirm {
            let review = prior.filter(|r| r.matches(msg, &scope)).context(STALE)?;
            if !msg["approved"].as_bool().context(STALE)? {
                return Ok(json!({"review_id":review.id,"generation":msg["generation"],
                    "pid":msg["pid"],"status":"declined"}));
            }
            Some(review)
        } else {
            None
        };
        let _guard = Admission::reserve(self, chat, peer, "")?;
        let binding = self.release_binding(chat, msg).await?;
        ensure!(
            !*self.stopping.borrow() && !peer.out.is_closed() && scope.strong_count() > 0,
            "{STALE}"
        );
        if let Some(review) = prior {
            ensure!(
                review.binding == binding && review.matches(msg, &scope),
                "{STALE}"
            );
            let generation = binding["generation"].as_u64().context(STALE)?;
            let result = self.kernels.release_idle(chat, generation).await?;
            ensure!(
                result["status"] == "closed" && result["previous_generation"] == generation,
                "{STALE}"
            );
            Ok(
                json!({"review_id":review.id,"generation":generation,"pid":binding["pid"],"status":"closed"}),
            )
        } else {
            let review = Review {
                id: secret()?,
                request: request.to_owned(),
                scope,
                created: Instant::now(),
                binding,
            };
            let preview = review.preview();
            peer.kernel_release_review = Some(review);
            Ok(preview)
        }
    }

    pub(super) async fn reviewed_kernel_release(
        self: &Arc<Self>,
        peer: &mut Peer,
        msg: &Value,
    ) -> Result<()> {
        let confirm = msg["type"] == "kernel:release:confirm";
        let kind = if confirm {
            "kernel:release:confirmed"
        } else {
            "kernel:release:reviewed"
        };
        let mut reply =
            json!({"type":kind,"chat_id":peer.viewed,"request_id":msg["request_id"],"ok":false});
        match self.decide_kernel_release(peer, msg, confirm).await {
            Ok(result) => {
                reply["ok"] = true.into();
                reply[if confirm { "result" } else { "review" }] = result;
            }
            Err(_) => {
                reply["error"] =
                    "Release unavailable. Refresh the current kernel before trying again.".into();
            }
        }
        send(&peer.out, reply).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_authority_expires_on_the_same_live_view() {
        let view = Arc::new(());
        let scope = Arc::downgrade(&view);
        let mut review = Review {
            id: "release".into(),
            request: "read".into(),
            scope: scope.clone(),
            created: Instant::now(),
            binding: json!({"chat_id":"main","generation":3,"pid":456}),
        };
        let msg = json!({"chat_id":"main","generation":3,"pid":456,
            "request_id":"decision","review_id":"release"});
        assert!(review.matches(&msg, &scope));
        review.created -= TTL;
        assert!(!review.matches(&msg, &scope));
    }
}

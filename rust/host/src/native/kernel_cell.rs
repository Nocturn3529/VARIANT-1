use super::{secret, send, Admission, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

const TTL: Duration = Duration::from_secs(30);
const STALE: &str = "Cell action unconfirmed. Refresh Recent cells before deciding again.";

pub(super) struct Review {
    id: String,
    request: String,
    created: Instant,
    scope: Weak<()>,
    binding: Value,
}

fn matches_target(binding: &Value, msg: &Value) -> bool {
    ["action", "pid", "generation", "execution_id"]
        .iter()
        .all(|field| binding["control"][field] == msg[field])
        && binding["history_sequence"] == msg["history_sequence"]
        && binding["chat_id"] == msg["chat_id"]
}

impl Review {
    fn matches(&self, scope: &Weak<()>, msg: &Value) -> bool {
        self.created.elapsed() < TTL
            && self.scope.ptr_eq(scope)
            && scope.strong_count() > 0
            && self.id == msg["review_id"]
            && self.request != msg["request_id"]
            && matches_target(&self.binding, msg)
    }

    fn target(&self) -> Value {
        let mut target = self.binding["control"].clone();
        target["history_sequence"] = self.binding["history_sequence"].clone();
        target["review_id"] = self.id.clone().into();
        target
    }

    fn preview(&self) -> Value {
        let mut target = self.target();
        target["schema"] = "variant1.kernel-cell-review.v1".into();
        target["chat_id"] = self.binding["chat_id"].clone();
        target["expires_in_ms"] = json!(TTL.as_millis());
        target
    }

    fn result(&self, status: &str) -> Value {
        let mut target = self.target();
        target["status"] = status.into();
        target
    }
}

impl Native {
    pub(super) async fn cell_binding(
        &self,
        peer: &Peer,
        sequence: &Value,
        reviewing: bool,
        reserved: Option<&str>,
    ) -> Result<Value> {
        let manager = self.kernels.clone();
        let chat = peer.viewed.clone();
        let (head, state, history, policy) = self
            .db(move |store| {
                ensure!(!store.is_gateway(&chat)?, "{STALE}");
                let head = store.head(&chat)?;
                let state = manager.live_status(&chat)?;
                ensure!(
                    matches!(state["state"].as_str(), Some("ready" | "busy")),
                    "{STALE}"
                );
                let history = manager.history_head(&chat)?;
                let policy = if reviewing {
                    let policy = manager.continuity_status(&chat)?["policy"].take();
                    ensure!(policy.is_object(), "{STALE}");
                    policy
                } else {
                    Value::Null
                };
                Ok((head, state, history, policy))
            })
            .await?;
        let chat = &peer.viewed;
        ensure!(
            !self.deletions.blocked(chat)
                && !self.workers.busy(chat)
                && *sequence == history
                && state["generation"]
                    .as_u64()
                    .is_some_and(|n| (1..(1 << 53)).contains(&n))
                && state["pid"]
                    .as_u64()
                    .is_some_and(|n| (2..=u32::MAX as u64).contains(&n)),
            "{STALE}"
        );
        let active = self.active.lock().unwrap();
        let run = active.get(chat);
        let cell = &state["current_cell"];
        let (action, execution, identity) = if state["state"] == "ready" {
            ensure!(
                cell.is_null()
                    && state["queued_cells"] == 0
                    && run.map(|r| r.id.as_str()) == reserved,
                "{STALE}"
            );
            ("restart", "", Value::Null)
        } else {
            let run = run.context(STALE)?;
            let id = cell["execution_id"].as_str().context(STALE)?;
            ensure!(
                reserved.is_none()
                    && run.owner == peer.id
                    && !run.ticket.is_empty()
                    && !run.finalizing
                    && !*run.cancel.borrow()
                    && cell["run_id"] == run.id
                    && id.len() == 48
                    && id.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f')),
                "{STALE}"
            );
            (
                "interrupt",
                id,
                json!({"run":run.id,"admission":run.admission}),
            )
        };
        Ok(
            json!({"control":{"action":action,"pid":state["pid"],"generation":state["generation"],
            "execution_id":execution},"chat_id":chat,"history_sequence":history,
            "head":head,"policy":policy,"run":identity}),
        )
    }

    async fn decide_cell_control(
        self: &Arc<Self>,
        peer: &mut Peer,
        msg: &Value,
        confirm: bool,
    ) -> Result<Value> {
        let prior = peer.kernel_cell_review.take();
        let scope = self.cell_view(peer, msg).context(STALE)?;
        let chat = &peer.viewed;
        ensure!(
            msg["type"]
                == if confirm {
                    "kernel:cell:confirm"
                } else {
                    "kernel:cell:review"
                }
                && msg
                    .as_object()
                    .is_some_and(|m| m.len() == if confirm { 10 } else { 8 })
                && matches!(msg["action"].as_str(), Some("restart" | "interrupt")),
            "{STALE}"
        );
        let approved = if confirm {
            let review = prior.filter(|r| r.matches(&scope, msg)).context(STALE)?;
            if !msg["approved"].as_bool().context(STALE)? {
                return Ok(review.result("declined"));
            }
            Some(review)
        } else {
            None
        };
        let _access = self.claim_window(chat, &peer.id).context(STALE)?;
        let restart = msg["action"] == "restart";
        let reservation = if restart && approved.is_some() {
            Some(Admission::reserve(self, chat, peer, "")?)
        } else {
            None
        };
        let binding = self
            .cell_binding(
                peer,
                &msg["history_sequence"],
                true,
                reservation.as_ref().map(|r| r.run.id.as_str()),
            )
            .await?;
        ensure!(
            matches_target(&binding, msg)
                && self
                    .cell_view(peer, msg)
                    .is_some_and(|current| current.ptr_eq(&scope))
                && !*self.stopping.borrow(),
            "{STALE}"
        );
        if let Some(review) = approved {
            ensure!(
                review.binding == binding && review.matches(&scope, msg),
                "{STALE}"
            );
            let generation = msg["generation"].as_u64().context(STALE)?;
            if restart {
                let result = self.kernels.restart(chat, Some(generation)).await?;
                ensure!(
                    result["status"] == "closed"
                        && result["previous_generation"] == generation
                        && result["runtime_chat_id"] == *chat,
                    "{STALE}"
                );
                Ok(review.result("closed"))
            } else {
                let execution = msg["execution_id"].as_str().context(STALE)?;
                let result = self
                    .kernels
                    .interrupt_execution(chat, generation, execution)?;
                ensure!(
                    result["status"] == "requested"
                        && result["execution_id"] == execution
                        && result["kernel_generation"] == generation
                        && result["runtime_chat_id"] == *chat,
                    "{STALE}"
                );
                Ok(review.result("requested"))
            }
        } else {
            let review = Review {
                id: secret()?,
                request: msg["request_id"].as_str().context(STALE)?.to_owned(),
                created: Instant::now(),
                scope,
                binding,
            };
            let preview = review.preview();
            peer.kernel_cell_review = Some(review);
            Ok(preview)
        }
    }

    pub(super) async fn reviewed_cell_control(
        self: &Arc<Self>,
        peer: &mut Peer,
        msg: &Value,
    ) -> Result<()> {
        let confirm = msg["type"] == "kernel:cell:confirm";
        let kind = if confirm {
            "kernel:cell:confirmed"
        } else {
            "kernel:cell:reviewed"
        };
        let mut reply =
            json!({"type":kind,"chat_id":peer.viewed,"request_id":msg["request_id"],"ok":false});
        match self.decide_cell_control(peer, msg, confirm).await {
            Ok(body) => {
                reply["ok"] = true.into();
                reply[if confirm { "result" } else { "review" }] = body;
            }
            Err(_) => reply["error"] = STALE.into(),
        }
        send(&peer.out, reply).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_review_requires_the_original_live_window_and_expires_at_the_deadline() {
        let owner = Arc::new(());
        let other = Arc::new(());
        let scope = Arc::downgrade(&owner);
        let mut review = Review {
            id: "proof".into(),
            request: "preview".into(),
            created: Instant::now(),
            scope: scope.clone(),
            binding: json!({"chat_id":"chat","history_sequence":5,
                "control":{"action":"restart","pid":12,"generation":4,"execution_id":""}}),
        };
        let mut decision = review.target();
        decision["chat_id"] = "chat".into();
        decision["request_id"] = "decision".into();
        assert!(review.matches(&scope, &decision));
        assert!(!review.matches(&Arc::downgrade(&other), &decision));
        review.created = Instant::now() - TTL;
        assert!(!review.matches(&scope, &decision));
        review.created = Instant::now();
        drop(owner);
        assert!(!review.matches(&scope, &decision));
    }
}

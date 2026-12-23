use super::{field, secret, send, Admission, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

pub(super) fn resume_phrase(text: &str) -> bool {
    static RESUME: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)^(?:(?:please|pls|plz|hey|ok|okay)\s+)?(?:task:resume|(?:resume|continue)(?:\s+(?:the\s+)?(?:previous\s+)?task)?)\s*[.!?]*$").unwrap()
    });
    RESUME.is_match(text.trim())
}

pub(super) fn guard(
    native: &Native,
    store: &variant1_host::sessions::SessionStore,
    sid: &str,
) -> Result<()> {
    ensure!(
        native
            .ledger
            .reply_notice(store, sid, "admission")?
            .is_none(),
        "transcript_commit_required"
    );
    ensure!(
        !store.legacy_commit_pending(sid)?,
        "legacy_transcript_commit_required"
    );
    Ok(())
}

struct Offer {
    scope: Weak<()>,
    challenge: String,
    task: Value,
    legacy: bool,
    issued: Instant,
}

#[derive(Default)]
pub(super) struct Review(Mutex<Option<Offer>>);

fn identity(msg: &Value, kind: &str) -> Value {
    let mut result = json!({"type":kind});
    for key in [
        "session_id",
        "request_id",
        "client_id",
        "ticket_id",
        "task_id",
        "admission_id",
        "checkpoint_id",
    ] {
        if let Some(id) = msg[key]
            .as_str()
            .filter(|v| v.len() <= 512 && !v.chars().any(char::is_control))
        {
            result[key] = id.into();
        }
    }
    result
}

fn valid_id(msg: &Value, key: &str, limit: usize) -> bool {
    msg[key].as_str().is_some_and(|id| {
        !id.is_empty() && id == id.trim() && id.len() <= limit && !id.chars().any(char::is_control)
    })
}

fn visible(native: &Native, peer: &Peer, sid: &str) -> bool {
    peer.pinned.is_none()
        && !sid.is_empty()
        && sid == peer.viewed
        && !peer.out.is_closed()
        && native.listeners.lock().is_ok_and(|peers| {
            peers
                .get(&peer.id)
                .is_some_and(|p| p.viewed == sid && p.pinned.is_none())
        })
}

impl Review {
    fn take(&self, msg: &Value) -> Result<Offer> {
        ensure!(
            msg["text"] == ""
                && msg["resume"] == true
                && msg["confirmed"] == true
                && valid_id(msg, "request_id", 256)
                && valid_id(msg, "client_id", 256)
                && msg
                    .as_object()
                    .is_some_and(|row| row.keys().all(|k| matches!(
                        k.as_str(),
                        "type"
                            | "session_id"
                            | "request_id"
                            | "client_id"
                            | "ticket_id"
                            | "task_id"
                            | "admission_id"
                            | "checkpoint_id"
                            | "text"
                            | "resume"
                            | "confirmed"
                    ))),
            "invalid recovery request"
        );
        let mut pending = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("reply review unavailable"))?;
        ensure!(
            pending
                .as_ref()
                .is_some_and(|review| review.scope.strong_count() > 0
                    && review.issued.elapsed() < Duration::from_secs(300)
                    && [
                        "session_id",
                        "task_id",
                        "ticket_id",
                        "admission_id",
                        "checkpoint_id"
                    ]
                    .iter()
                    .all(|key| msg[*key] == review.task[*key])),
            "stale reply review"
        );
        pending.take().context("missing reply review")
    }
}

impl Native {
    async fn recovery_offer(&self, peer: &Peer, sid: &str) -> Option<Value> {
        *peer.origin.review.0.lock().ok()? = None;
        let scope = self.review_scope(sid, &peer.id)?;
        if sid.is_empty() || self.active.lock().ok()?.contains_key(sid) {
            return None;
        }
        let challenge = secret().ok()?;
        let nonce = challenge.clone();
        let ledger = self.ledger.clone();
        let id = sid.to_owned();
        let (task, legacy) = self
            .db(move |store| {
                let task = ledger.reply_notice(&store, &id, &nonce)?;
                if task.is_none() {
                    return Ok(store
                        .legacy_reply_notice(&id, &nonce)?
                        .map(|task| (task, true)));
                }
                if task.is_some() && store.is_gateway(&id)? {
                    return Ok(None);
                }
                Ok(task.map(|task| (task, false)))
            })
            .await
            .ok()??;
        if self.deletions.blocked(sid)
            || scope.strong_count() == 0
            || !self.admits(sid, &peer.id)
            || self.active.lock().ok()?.contains_key(sid)
        {
            return None;
        }
        *peer.origin.review.0.lock().ok()? = Some(Offer {
            scope,
            challenge,
            task: task.clone(),
            legacy,
            issued: Instant::now(),
        });
        Some(task)
    }

    pub(in crate::native) async fn reply_notice(&self, peer: &Peer, sid: &str) -> Option<Value> {
        let mut event = self.recovery_offer(peer, sid).await?;
        event["type"] = "orphaned_task".into();
        Some(event)
    }

    pub(in crate::native) async fn recovery_status(&self, peer: &Peer, msg: &Value) -> Result<()> {
        let mut result = identity(msg, "chat:recovery");
        let sid = field(msg, "session_id");
        result["task"] = Value::Null;
        if visible(self, peer, sid)
            && valid_id(msg, "session_id", 256)
            && valid_id(msg, "request_id", 256)
        {
            result["task"] = self.recovery_offer(peer, sid).await.unwrap_or_default();
        } else {
            result["error"] = "resume_unavailable".into();
        }
        send(&peer.out, result).await
    }

    pub(super) async fn recover_answer(self: &Arc<Self>, peer: &Peer, msg: &Value) -> Result<()> {
        let mut result = identity(msg, "chat:rejected");
        result["error"] = "resume_unavailable".into();
        let sid = field(msg, "session_id");
        if msg["resume"] != true || !visible(self, peer, sid) || !self.interactive_chat(sid).await {
            return send(&peer.out, result).await;
        }
        let Ok(offer) = peer.origin.review.take(msg) else {
            return send(&peer.out, result).await;
        };
        let Ok(guard) = Admission::reserve(self, sid, peer, "") else {
            return send(&peer.out, result).await;
        };
        let ledger = self.ledger.clone();
        let restored = self
            .db(move |store| {
                ensure!(
                    !*guard.run.cancel.borrow()
                        && !*guard.native.stopping.borrow()
                        && !guard.out.is_closed()
                        && !guard.native.deletions.blocked(&guard.sid)
                        && !store.is_gateway(&guard.sid)?,
                    "recovery owner unavailable"
                );
                if offer.legacy {
                    store.finish_legacy_reply(&guard.sid, &offer.challenge, &offer.task)
                } else {
                    ledger.finish_saved_reply(&store, &guard.sid, &offer.challenge, &offer.task)
                }
            })
            .await;
        if restored.is_err() {
            result["error"] = "recovery_failed".into();
            return send(&peer.out, result).await;
        }
        let mut receipt = identity(msg, "chat:recovered");
        receipt["settled"] = true.into();
        send(&peer.out, receipt).await
    }
}

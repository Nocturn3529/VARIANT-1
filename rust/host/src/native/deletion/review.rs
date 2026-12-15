use super::super::{field, secret, send, windows, Listener, Native, Peer, Run};
use super::Deleted;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, MutexGuard, Weak};
use std::time::{Duration, Instant};
use variant1_host::sessions::{DeletionPlan, SessionStore};

const TTL: Duration = Duration::from_secs(30);
const BUSY: &str = "session busy";
const STALE: &str = "stale_deletion_plan";
const DENIED: &str = "deletion unavailable";

pub(in crate::native) struct Review {
    token: String,
    request: String,
    owner: String,
    sid: String,
    scope: Weak<()>,
    issued: Instant,
    plan: DeletionPlan,
    queues: Vec<u64>,
}

struct Locks<'a> {
    _active: MutexGuard<'a, HashMap<String, Run>>,
    listeners: MutexGuard<'a, HashMap<String, Listener>>,
    blocked: MutexGuard<'a, HashSet<String>>,
}

fn identifier(id: &str) -> bool {
    !id.is_empty()
        && id.trim() == id
        && id.chars().count() <= 256
        && !id.chars().any(char::is_control)
}

fn request_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(pos, c)| match pos {
            8 | 13 | 18 | 23 => c == b'-',
            14 => c == b'4',
            19 => matches!(c, b'8' | b'9' | b'a' | b'b'),
            _ => c.is_ascii_hexdigit() && !c.is_ascii_uppercase(),
        })
}

fn fresh(issued: Instant) -> bool {
    issued.elapsed() < TTL
}

impl Review {
    fn describe(&self, result: &mut Value) {
        result["title"] = json!(self.plan.title);
        result["review_id"] = json!(self.token);
        result["scope"] = json!(if self.plan.whole_conversation() {
            "conversation"
        } else {
            "branch"
        });
        result["affected"] = json!(self.plan.owners);
    }

    fn check_idle(&self, host: &Native, store: &SessionStore) -> Result<()> {
        for id in &self.plan.owners {
            ensure!(
                host.ledger.reply_notice(store, id, "deletion")?.is_none()
                    && !store.legacy_commit_pending(id)?,
                BUSY
            );
        }
        Ok(())
    }

    fn lock<'a>(&self, host: &'a Native) -> Result<Locks<'a>> {
        let active = host.active.try_lock().ok().context(BUSY)?;
        let listeners = host.listeners.try_lock().ok().context(BUSY)?;
        let blocked = host.deletions.blocked.try_lock().ok().context(BUSY)?;
        let origin = listeners.get(&self.owner).context(STALE)?;
        ensure!(
            !host.trial
                && !*host.stopping.borrow()
                && origin.pinned.is_none()
                && !origin.out.is_closed()
                && origin.submitting.as_deref() == Some(self.sid.as_str())
                && windows::inline(&listeners, &self.sid, &self.owner)
                && self.scope.ptr_eq(&Arc::downgrade(&origin.review_scope))
                && fresh(self.issued),
            STALE
        );
        let owners = &self.plan.owners;
        ensure!(
            owners
                .iter()
                .all(|id| !active.contains_key(id) && !blocked.contains(id))
                && listeners.iter().all(|(key, socket)| {
                    key == &self.owner
                        || (socket
                            .pinned
                            .as_ref()
                            .is_some_and(|id| !owners.contains(id))
                            && !owners.contains(&socket.viewed)
                            && socket
                                .submitting
                                .as_ref()
                                .is_none_or(|id| !owners.contains(id)))
                }),
            BUSY
        );
        Ok(Locks {
            _active: active,
            listeners,
            blocked,
        })
    }

    fn commit(&self, host: &Native, store: &SessionStore) -> Result<String> {
        self.check_idle(host, store)?;
        let default = host.catalog.new_chat_route();
        let (next, (mut locks, _queues)) =
            store.checked_tombstone(&self.plan, &default, |next| {
                ensure!(
                    identifier(next) && !self.plan.owners.iter().any(|sid| sid == next),
                    DENIED
                );
                let queues = host.ledger.idle_queues(&self.plan.owners)?;
                ensure!(queues.revisions == self.queues, STALE);
                Ok((self.lock(host)?, queues))
            })?;
        for id in &self.plan.owners {
            locks.blocked.insert(id.clone());
            windows::invalidate_view(&mut locks.listeners, id);
        }
        Ok(next)
    }

    async fn delete(self, host: Arc<Native>) -> Result<Deleted> {
        let _guard = host.deletions.serial.lock().await;
        let current = host.clone();
        let (next, plan, owner) = host
            .db(move |store| {
                let next = self.commit(&current, &store)?;
                Ok((next, self.plan, self.owner))
            })
            .await?;
        for id in &plan.owners {
            host.detach_server_chat(id);
        }
        Ok(host.finish_deleted(plan.owners, next, &owner, None).await)
    }
}

impl Native {
    async fn deletion_step(
        self: &Arc<Self>,
        peer: &mut Peer,
        msg: &Value,
        confirm: bool,
    ) -> Result<(Value, Option<String>)> {
        let previous = peer.deletion_review.take();
        let request = field(msg, "request_id");
        let id = field(msg, "id");
        ensure!(
            !self.trial
                && peer.pinned.is_none()
                && peer.viewed == id
                && identifier(id)
                && msg["id"] == id
                && request_id(request)
                && msg["request_id"] == request
                && msg["type"]
                    == if confirm {
                        "chat:delete:confirm"
                    } else {
                        "chat:delete:review"
                    }
                && msg
                    .as_object()
                    .is_some_and(|obj| obj.len() == if confirm { 5 } else { 3 }),
            DENIED
        );
        let _access = self.claim_window(id, &peer.id).context(BUSY)?;
        let mut data = json!({});
        if confirm {
            let review = previous.context(STALE)?;
            ensure!(
                review.sid == id
                    && review.owner == peer.id
                    && request != review.request
                    && msg["approved"] == true
                    && msg["review_id"] == review.token
                    && fresh(review.issued),
                STALE
            );
            review.describe(&mut data);
            let deleted = tokio::spawn(review.delete(self.clone())).await??;
            data["next_id"] = json!(deleted.fallback);
            data["cleanup_pending"] = json!(deleted.pending);
            return Ok((data, Some(deleted.fallback)));
        }
        let scope = self.review_scope(id, &peer.id).context(BUSY)?;
        let owner = peer.id.clone();
        let sid = id.to_owned();
        let request = request.to_owned();
        let host = self.clone();
        let review = self
            .db(move |store| {
                let plan = store.deletion_plan(&sid).context(DENIED)?;
                ensure!(
                    (1..=256).contains(&plan.owners.len())
                        && plan.owners.iter().all(|id| identifier(id))
                        && !plan.title.trim().is_empty()
                        && plan.title.chars().count() <= 512
                        && !plan.title.chars().any(char::is_control),
                    DENIED
                );
                let mut review = Review {
                    token: secret()?,
                    request,
                    owner,
                    sid,
                    scope,
                    issued: Instant::now(),
                    plan,
                    queues: Vec::new(),
                };
                review.check_idle(&host, &store)?;
                let queues = host.ledger.idle_queues(&review.plan.owners)?;
                let _locks = review.lock(&host)?;
                review.queues = queues.revisions;
                review.issued = Instant::now();
                Ok(review)
            })
            .await?;
        review.describe(&mut data);
        data["expires_in_ms"] = json!(TTL.as_millis());
        peer.deletion_review = Some(review);
        Ok((data, None))
    }

    pub(in crate::native) async fn reviewed_deletion(
        self: &Arc<Self>,
        peer: &mut Peer,
        msg: &Value,
    ) -> Result<()> {
        let confirm = field(msg, "type") == "chat:delete:confirm";
        let (mut response, next) = match self.deletion_step(peer, msg, confirm).await {
            Ok((mut result, next)) => {
                result["ok"] = true.into();
                (result, next)
            }
            Err(err) => {
                let code = match err.to_string().as_str() {
                    BUSY => "busy",
                    STALE => "stale",
                    DENIED => "unavailable",
                    _ if confirm => "unconfirmed",
                    _ => "unavailable",
                };
                (json!({"ok":false, "reason_code":code}), None)
            }
        };
        let id = field(msg, "id");
        let request = field(msg, "request_id");
        response["type"] = "chat:delete:result".into();
        response["action"] = json!(if confirm { "confirm" } else { "review" });
        response["id"] = json!(if identifier(id) { id } else { "" });
        response["request_id"] = json!(if request_id(request) { request } else { "" });
        send(&peer.out, response).await?;
        if let Some(next) = next {
            let items = self.db(|store| store.list()).await?;
            send(
                &peer.out,
                json!({"type":"chat:sessions","items":items,"active_id":next}),
            )
            .await?;
            self.session(peer, &next, None).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_is_short_lived_and_requests_require_new_lowercase_uuid_v4() {
        assert!(fresh(Instant::now()));
        assert!(!fresh(Instant::now() - TTL));
        assert!(request_id("efbacd09-bdc1-405a-81ab-2533a468d16b"));
        assert!(!request_id("efbacd09-bdc1-105a-81ab-2533a468d16b"));
        assert!(!request_id("efbacd09-bdc1-405a-11ab-2533a468d16b"));
        assert!(!request_id("Efbacd09-bdc1-405a-81ab-2533a468d16b"));
    }
}

use super::{token, Admission, Native, Peer, STALE};
use crate::native::secret;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::task::spawn_blocking;
use variant1_host::sessions::SessionHead;

const TTL: Duration = Duration::from_secs(30);

pub(in crate::native) struct Review {
    scope: Weak<()>,
    request: String,
    issued: Instant,
    head: SessionHead,
    goal: Option<(String, u64)>,
    catalog: Value,
    proof: Value,
}

fn authority(host: &Native, sid: &str) -> Result<u64> {
    host.tools.mutation_status(sid, 1)?["authority"]["authority_revision"]
        .as_u64()
        .context(STALE)
}

impl Review {
    pub(in crate::native) fn preview(&self) -> Value {
        self.proof.clone()
    }

    pub(super) fn queue(&self) -> &Value {
        &self.proof["queue"]
    }

    pub(super) fn check(
        &self,
        host: &Native,
        peer: &Peer,
        msg: &Value,
        proof: &Value,
    ) -> Result<()> {
        let scope = host.review_scope(&peer.viewed, &peer.id).context(STALE)?;
        ensure!(
            self.scope.ptr_eq(&scope)
                && self.issued.elapsed() < TTL
                && self.head.session_id == peer.viewed
                && self.request != msg["request_id"]
                && proof == &self.proof,
            STALE
        );
        Ok(())
    }

    pub(super) fn revalidate(
        &self,
        host: &Native,
        head: &SessionHead,
        catalog: &Value,
        goal: Option<(String, u64)>,
    ) -> Result<()> {
        ensure!(
            &self.head == head
                && &self.catalog == catalog
                && self.goal == goal
                && !host.workers.busy(&head.session_id)
                && self.proof["mutation_revision"]
                    == authority(host, &head.session_id).context(STALE)?
                && self.scope.strong_count() > 0
                && self.issued.elapsed() < TTL,
            STALE
        );
        Ok(())
    }
}

impl Native {
    pub(in crate::native) async fn review_parked_catalog(
        self: &Arc<Self>,
        peer: &Peer,
        msg: &Value,
        displayed: &Value,
    ) -> Result<Review> {
        let sid = peer.viewed.clone();
        let request = token(&msg["request_id"]).context(STALE)?.to_owned();
        ensure!(
            !self.trial
                && peer.pinned.is_none()
                && !peer.out.is_closed()
                && msg["chat_id"] == sid
                && msg.as_object().is_some_and(|m| m.len() == 4)
                && displayed["chat_id"] == sid
                && displayed["rebase_required"] == true
                && self.interactive_chat(&sid).await,
            STALE
        );
        let scope = self.review_scope(&sid, &peer.id).context(STALE)?;
        let admission = Admission::reserve(self, &sid, peer, "")?;
        let queue = msg["parked_queue"].clone();
        let host = self.clone();
        let displayed = displayed.clone();
        spawn_blocking(move || {
            let _owner = admission;
            let head = host.store.head(&sid)?;
            let catalog = host.tools.catalog_status(&sid)?;
            // tools:get can hide unavailable aliases. Compare the catalog metadata,
            // then bind the complete unfiltered snapshot to the one-use review.
            ensure!(
                catalog.as_object().is_some_and(|row| row.iter().all(|(key, value)| {
                    key == "catalog_index" || displayed.get(key) == Some(value)
                }))
                    && !host.workers.busy(&sid)
                    && host.kernels.live_status(&sid)?["state"] == "absent",
                STALE
            );
            let mutation_revision = authority(&host, &sid)?;
            host.work.with_inactive_goal(&sid, |goal| {
                host.ledger.with_catalog_queue(&sid, Some(&queue), || {
                    ensure!(scope.strong_count() > 0 && !*host.stopping.borrow(), STALE);
                    Ok(Review {
                        scope,
                        request,
                        issued: Instant::now(),
                        head,
                        goal,
                        catalog,
                        proof: json!({"review_id":secret()?, "queue":queue, "mutation_revision":mutation_revision}),
                    })
                })
            })
        })
        .await?
    }
}

use super::super::{windows, Admission, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::sync::Arc;

const STALE: &str = "project_review_stale";

impl Native {
    pub(super) async fn release_project(&self, chat: &str) -> Result<()> {
        self.revoke_desktop(chat).await?;
        self.browser.external.release(chat).await?;
        self.integrations.grants.revoke(chat, None);
        self.integrations.connectors.disconnect_chat(chat).await?;
        let status = self.kernels.live_status(chat)?;
        if let Some(generation) = status["generation"].as_u64().filter(|n| *n > 0) {
            self.kernels.retire(chat, generation).await?;
        }
        Ok(())
    }

    pub(super) async fn rebind_foreign(
        self: &Arc<Self>,
        peer: &Peer,
        chat: &str,
        msg: &Value,
    ) -> Result<Value> {
        let root = msg["root"]
            .as_str()
            .context("invalid_project_root")?
            .to_owned();
        let revision = msg["expected_project_revision"].as_i64().context(STALE)?;
        ensure!(
            peer.pinned.is_none()
                && peer.viewed == chat
                && msg["chat_id"] == chat
                && msg["type"] == "chat:project:set"
                && msg.as_object().is_some_and(|obj| obj.len() == 5)
                && msg["request_id"].as_str().is_some_and(|id| !id.is_empty()
                    && id.len() <= 128
                    && id.bytes().all(|b| b.is_ascii_graphic()))
                && revision >= 0
                && self.interactive_chat(chat).await,
            STALE
        );
        let _access = self.claim_window(chat, &peer.id).context(STALE)?;
        let scope = self.review_scope(chat, &peer.id).context(STALE)?;
        let guard = Admission::reserve(self, chat, peer, "")
            .map_err(|_| anyhow::anyhow!("session_busy"))?;
        let host = self.clone();
        let sid = chat.to_owned();
        tokio::spawn(async move {
            let current = host.clone();
            let id = sid.clone();
            let owner = guard.run.owner.clone();
            let (change, queue_revision) = host
                .db(move |store| {
                    let queue = current
                        .attachment_idle(&id, &owner)
                        .context("session_busy")?;
                    Ok((store.prepare_project_rebind(&id, &root, revision)?, queue))
                })
                .await?;
            host.release_project(&sid).await?;
            let current = host.clone();
            host.db(move |store| {
                let owner = &guard.run.owner;
                ensure!(
                    current
                        .attachment_idle(&sid, owner)
                        .context("session_busy")?
                        == queue_revision,
                    STALE
                );
                let (result, mut listeners) = store.commit_project_rebind(change, || {
                    let queue = current.ledger.snapshot(&sid)?;
                    ensure!(
                        queue["revision"] == queue_revision
                            && queue["items"].as_array().is_some_and(Vec::is_empty),
                        "session_busy"
                    );
                    let listeners = current.listeners.try_lock().ok().context(STALE)?;
                    ensure!(
                        scope.strong_count() > 0
                            && !guard.out.is_closed()
                            && !*guard.run.cancel.borrow()
                            && !*current.stopping.borrow()
                            && windows::inline(&listeners, &sid, owner),
                        STALE
                    );
                    Ok(listeners)
                })?;
                windows::invalidate_view(&mut listeners, &sid);
                current.detach_server_chat(&sid);
                current.browser.clear_capture(&sid);
                Ok(result)
            })
            .await
        })
        .await?
    }
}

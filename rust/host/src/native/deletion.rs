mod review;

use super::{field, send, Native, Peer};
use anyhow::{ensure, Context, Result};
pub(super) use review::Review;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use tokio::time::{sleep, timeout, Duration};

#[derive(Default)]
pub(super) struct Deletions {
    blocked: Mutex<HashSet<String>>,
    pub(super) serial: tokio::sync::Mutex<Cleanup>,
}

#[derive(Default)]
pub(super) struct Cleanup {
    retrying: bool,
    runtime_retired: HashMap<String, Vec<String>>,
}

impl Deletions {
    pub(super) fn blocked(&self, chat: &str) -> bool {
        self.blocked.lock().unwrap().contains(chat)
    }
}

struct Deleted {
    fallback: String,
    owners: Vec<String>,
    pending: bool,
}

impl Native {
    async fn cleanup_runtime(&self, chat: &str, journals: &mut Vec<String>) -> Result<bool> {
        self.telemetry.forget(chat).await;
        self.speech.cancel(chat).await;
        self.integrations.grants.revoke(chat, None);
        let mut cleared = self.revoke_desktop(chat).await.is_ok();
        cleared &= self.browser.retire(chat).await.is_ok();
        cleared &= self
            .integrations
            .connectors
            .tombstone_chat(chat)
            .await
            .is_ok();
        let id = chat.to_string();
        let plugins = self.integrations.plugins.clone();
        let extensions = self.integrations.extensions.clone();
        let context = self.context.clone();
        let browser = self.browser.preferences.clone();
        let journal = self.browser.journal.get().cloned();
        let work = self.work.clone();
        let records = tokio::task::spawn_blocking(move || -> Result<(bool, bool)> {
            let mut retired = plugins.cancel_chat(&id).is_ok();
            retired &= extensions.clear_dev_mounts(&id).is_ok();
            retired &= context.delete_chat(&id).is_ok();
            let journal_done = journal.is_some_and(|journal| journal.delete(&id).is_ok());
            retired &= browser.delete(&id).is_ok();
            retired &= work
                .goal(&json!({"action":"delete_chat","chat_id":id}))
                .is_ok();
            let pending = work.retire_chat_jobs(&id)?;
            ensure!(retired, "chat records still pending");
            Ok((pending, journal_done))
        })
        .await;
        let kernel = self.kernels.tombstone_chat(chat).await;
        let tools = self.tools.clone();
        let id = chat.to_string();
        let snapshot = tokio::task::spawn_blocking(move || tools.tombstone_chat(&id)).await;
        kernel?;
        let snapshot = snapshot??;
        let (jobs, journal_done) = records??;
        if !journal_done {
            journals.push(chat.to_owned());
        }
        ensure!(cleared, "chat services still pending");
        Ok(!jobs && snapshot["pending"] == false && !self.workers.busy(chat))
    }

    async fn retire_children(&self, owner: &str, journals: &mut Vec<String>) -> Result<bool> {
        let children = self
            .child_request(json!({"action":"delete_chat","parent_chat_id":owner}))
            .await?;
        let mut complete = children["pending"] == false;
        for item in children["children"]
            .as_array()
            .context("child roster missing")?
        {
            let child = field(item, "child_chat_id");
            ensure!(child.starts_with("childchat_"), "invalid child");
            complete &= self.cleanup_runtime(child, journals).await.unwrap_or(false);
        }
        Ok(complete)
    }

    async fn finish_deletion(&self, owner: &str, cleanup: &mut Cleanup) -> Result<bool> {
        if let Some(journals) = cleanup.runtime_retired.get_mut(owner) {
            if !journals.is_empty() {
                let Some(journal) = self.browser.journal.get().cloned() else {
                    return Ok(false);
                };
                let chats = journals.clone();
                tokio::task::spawn_blocking(move || {
                    chats.iter().try_for_each(|id| journal.delete(id))
                })
                .await??;
                journals.clear();
            }
        } else {
            let id = owner.to_owned();
            self.record(move |ledger| ledger.tombstone(&[id])).await?;
            let mut journals = Vec::new();
            let children = self.retire_children(owner, &mut journals).await;
            let parent = self.cleanup_runtime(owner, &mut journals).await;
            self.usage.lock().unwrap().remove(owner);
            let (children, parent) = (children?, parent?);
            if !children || !parent {
                return Ok(false);
            }
            let pending = !journals.is_empty();
            cleanup.runtime_retired.insert(owner.to_owned(), journals);
            if pending {
                return Ok(false);
            }
        }
        let id = owner.to_owned();
        self.db(move |s| s.ack_tombstones(&[id])).await?;
        cleanup.runtime_retired.remove(owner);
        Ok(true)
    }

    async fn sweep_deletions(&self, owners: &[String], cleanup: &mut Cleanup) -> bool {
        let mut pending = false;
        for owner in owners {
            match self.finish_deletion(owner, cleanup).await {
                Ok(true) => (),
                Ok(false) => pending = true,
                Err(_) => {
                    pending = true;
                    eprintln!("[op] level=warn source=sessions event=cleanup_pending");
                }
            }
        }
        pending
    }

    fn resume_deletions(self: &Arc<Self>, cleanup: &mut Cleanup) {
        if cleanup.retrying {
            return;
        }
        cleanup.retrying = true;
        let native = Arc::downgrade(self);
        let mut stopping = self.stopping.subscribe();
        tokio::spawn(async move {
            let mut backoff = Duration::from_millis(250);
            loop {
                tokio::select! {
                    _ = sleep(backoff) => (),
                    _ = stopping.changed() => return,
                }
                let Some(native) = native.upgrade() else {
                    return;
                };
                let mut cleanup = native.deletions.serial.lock().await;
                if *native.stopping.borrow() {
                    return;
                }
                if let Ok(pending) = native.db(|s| s.pending_tombstones()).await {
                    native.browser.recover_journal().await;
                    if !native.sweep_deletions(&pending, &mut cleanup).await {
                        cleanup.retrying = false;
                        return;
                    }
                }
                backoff = (backoff * 2).min(Duration::from_secs(15));
            }
        });
    }

    pub(super) async fn recover_deletions(self: &Arc<Self>) -> Result<()> {
        let pending = self.db(|store| store.pending_tombstones()).await?;
        if pending.is_empty() {
            return Ok(());
        }
        self.deletions
            .blocked
            .lock()
            .unwrap()
            .extend(pending.iter().cloned());
        for owner in &pending {
            let roster = self
                .child_request(json!({"action":"delete_chat","parent_chat_id":owner}))
                .await?;
            let mut keys = vec![owner.clone()];
            for child in roster["children"]
                .as_array()
                .context("child roster missing")?
            {
                keys.push(
                    child["child_chat_id"]
                        .as_str()
                        .context("child owner missing")?
                        .to_owned(),
                );
            }
            let work = self.work.clone();
            tokio::task::spawn_blocking(move || -> Result<()> {
                for chat in keys {
                    work.retire_chat_jobs(&chat)?;
                }
                Ok(())
            })
            .await??;
        }
        let mut cleanup = self.deletions.serial.lock().await;
        if self.sweep_deletions(&pending, &mut cleanup).await {
            self.resume_deletions(&mut cleanup);
        }
        Ok(())
    }

    fn close_admission(&self, owners: &[String]) -> Result<()> {
        let active = self.active.lock().unwrap();
        let mut blocked = self.deletions.blocked.lock().unwrap();
        ensure!(
            !*self.stopping.borrow()
                && owners.iter().all(|id| !blocked.contains(id)
                    && active.get(id).is_none_or(|r| !r.ticket.is_empty())),
            "session busy"
        );
        for id in owners {
            blocked.insert(id.clone());
            self.detach_server_chat(id);
            if let Some(run) = active.get(id).filter(|r| !r.finalizing) {
                run.cancel.send_replace(true);
            }
        }
        Ok(())
    }

    async fn remove_owners(&self, sid: String, owners: Vec<String>) -> Result<String> {
        timeout(Duration::from_secs(8), async {
            loop {
                let drained = self.drained.notified();
                let idle = {
                    let active = self.active.lock().unwrap();
                    owners.iter().all(|id| !active.contains_key(id))
                };
                if idle {
                    break;
                }
                drained.await;
            }
        })
        .await
        .context("session still in use")?;
        ensure!(!*self.stopping.borrow(), "host stopping");
        let default = self.catalog.new_chat_route();
        self.db(move |store| {
            let plan = store.deletion_plan(&sid)?;
            ensure!(plan.owners == owners, "session ownership changed");
            store.tombstone_with_default(&plan, &default)
        })
        .await
    }

    async fn delete_owned(self: Arc<Self>, sid: String, origin: String) -> Result<Deleted> {
        let mut cleanup = self.deletions.serial.lock().await;
        let target = sid.clone();
        let owners = self
            .db(move |store| Ok(store.deletion_plan(&target)?.owners))
            .await?;
        self.close_admission(&owners)?;
        let fallback = match self.remove_owners(sid.clone(), owners.clone()).await {
            Ok(id) => id,
            Err(e) => {
                let mut blocked = self.deletions.blocked.lock().unwrap();
                for chat in &owners {
                    blocked.remove(chat);
                }
                return Err(e);
            }
        };
        Ok(self
            .finish_deleted(owners, fallback, &origin, Some(&sid), &mut cleanup)
            .await)
    }

    async fn finish_deleted(
        self: &Arc<Self>,
        owners: Vec<String>,
        fallback: String,
        origin: &str,
        legacy: Option<&str>,
        cleanup: &mut Cleanup,
    ) -> Deleted {
        let pending = self.sweep_deletions(&owners, cleanup).await;
        if pending {
            self.resume_deletions(cleanup);
        }
        for chat in &owners {
            self.notify(
                chat,
                json!({"type":"chat:session:deleted","session_id":chat,"id":chat,
                "cleanup_pending":pending}),
                legacy.is_none_or(|sid| chat == sid).then_some(origin),
            );
        }
        Deleted {
            owners,
            fallback,
            pending,
        }
    }

    pub(super) async fn delete_session(
        self: &Arc<Self>,
        peer: &mut Peer,
        msg: &Value,
    ) -> Result<()> {
        let sid = field(msg, "id");
        let key = field(msg, "request_id");
        let result = if peer.pinned.is_none()
            && msg.as_object().is_some_and(|object| {
                object.keys().all(|key| {
                    !matches!(
                        key.as_str(),
                        "review_id" | "approved" | "review" | "confirmed" | "affected" | "scope"
                    ) && !key.starts_with("expected_")
                })
            })
            && !sid.trim().is_empty()
            && !key.trim().is_empty()
            && key.chars().count() <= 512
            && ["session_id", "chat_id"]
                .iter()
                .all(|k| msg.get(*k).is_none_or(|v| v == sid))
        {
            tokio::spawn(self.clone().delete_owned(sid.to_owned(), peer.id.clone()))
                .await?
                .ok()
        } else {
            None
        };
        let Some(deleted) = result else {
            return send(&peer.out,json!({"type":"chat:session:error","operation":"chat:session:delete","session_id":sid,
                "request_id":key,"error":"Could not delete this conversation. Refresh the chat list."})).await;
        };
        send(
            &peer.out,
            json!({"type":"chat:session:deleted","id":sid,"session_id":sid,"request_id":key,
            "cleanup_pending":deleted.pending}),
        )
        .await?;
        let next = if deleted.owners.contains(&peer.viewed) {
            deleted.fallback
        } else {
            peer.viewed.clone()
        };
        self.list(peer).await?;
        self.session(peer, &next, None).await
    }
}

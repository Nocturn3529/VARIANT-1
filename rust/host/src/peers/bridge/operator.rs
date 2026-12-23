use super::{failure, identifier, now, Service};
use crate::peers::{store, Failure};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::{atomic::Ordering, Arc, Mutex, Weak};

#[derive(Default)]
pub(in crate::peers) struct Operator(Mutex<Vec<Weak<Service>>>);

impl super::PeerService {
    pub fn grok_runtime(
        &self,
        chat: &str,
        session: &str,
        profile: &str,
        epoch: i64,
        review: &str,
    ) -> Result<(u32, f64, std::path::PathBuf)> {
        let service = self.bridge.current()?.ok_or_else(unavailable)?;
        let live = service.live.lock().map_err(|_| unavailable())?;
        let time = now()?;
        let mut matches = live.iter().filter(|(_, lease)| {
            lease.owner.session == session && lease.expires > time && lease.owner.live()
        });
        let (id, lease) = matches.next().ok_or_else(unavailable)?;
        ensure!(
            matches.next().is_none()
                && epoch == lease.epoch
                && profile == service.publication.profile,
            unavailable()
        );
        let db = service.peers.read_db()?.ok_or_else(unavailable)?;
        let row = lease.checked(&db, id, time)?;
        let peer = lease.owner.peer();
        let (_, revision) = preference(&db, &peer)?;
        ensure!(
            row["status"] == "active"
                && review == review_id(&service, chat, &peer, id, epoch, revision),
            unavailable()
        );
        let cwd = row["metadata"]["cwd"].as_str().ok_or_else(unavailable)?;
        service.require_active()?;
        Ok((lease.owner.runtime, lease.owner.launched, cwd.into()))
    }
}

fn preference(db: &Connection, peer: &str) -> Result<(String, i64)> {
    let (mode, revision) = db
        .query_row(
            "SELECT mode,revision FROM peer_delivery_preference WHERE peer_id=?",
            [peer],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?
        .unwrap_or_else(|| ("inbox".into(), 0));
    ensure!(
        matches!(mode.as_str(), "inbox" | "agent_context_prompt") && revision >= 0,
        "invalid peer preference"
    );
    Ok((mode, revision))
}

fn unavailable() -> anyhow::Error {
    failure(
        "peer_unavailable",
        "Refresh peer connections before changing delivery.",
    )
}

fn review_id(
    service: &Service,
    chat: &str,
    peer: &str,
    id: &str,
    epoch: i64,
    revision: i64,
) -> String {
    let publication = &service.publication;
    let binding = json!([
        publication.profile,
        publication.instance,
        chat,
        peer,
        id,
        epoch,
        revision
    ]);
    format!("{:x}", Sha256::digest(binding.to_string().as_bytes()))
}

impl Operator {
    pub(super) fn bind(&self, service: &Arc<Service>) -> Result<()> {
        let mut slots = self.0.lock().map_err(|_| unavailable())?;
        slots.retain(|s| s.strong_count() > 0);
        slots.push(Arc::downgrade(service));
        Ok(())
    }

    fn current(&self) -> Result<Option<Arc<Service>>> {
        let slots = self.0.lock().map_err(|_| unavailable())?;
        let mut active = slots
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|bridge| !bridge.closed.load(Ordering::Acquire));
        let service = active.next();
        ensure!(active.next().is_none(), unavailable());
        Ok(service.filter(|bridge| bridge.require_active().is_ok()))
    }

    pub(in crate::peers) fn status(&self, chat: &str) -> Result<Value> {
        let mut result = json!({"adapter":"grok-peer-bridge","bridge_only":true,"guarded_delivery":true,
            "available":false,"installed":false,"published":false,"items":[]});
        let Some(service) = self.current()? else {
            return Ok(result);
        };
        let live = service.live.lock().map_err(|_| unavailable())?;
        let mut rows = BTreeMap::new();
        if !live.is_empty() {
            let db = service.peers.read_db()?.context("missing peer store")?;
            let time = now()?;
            for (id, lease) in live.iter() {
                if lease.expires <= time || !lease.owner.live() {
                    continue;
                }
                let row = match lease.checked(&db, id, time) {
                    Ok(row) => row,
                    Err(err)
                        if err
                            .downcast_ref::<Failure>()
                            .is_some_and(|e| e.code == "peer_connection_stale") =>
                    {
                        continue
                    }
                    Err(err) => return Err(err),
                };
                let peer = lease.owner.peer();
                let session = &lease.owner.session;
                let (preferred, revision) = preference(&db, &peer)?;
                let conflict = row["status"] == "conflicted" || rows.contains_key(&peer);
                let item = json!({"viewer_chat_id":chat,"binding_id":format!("session_{session}"),
                    "peer_id":peer,"session_id":session,"connection_epoch":lease.epoch,
                    "review_id":review_id(&service,chat,&peer,id,lease.epoch,revision),
                    "status":if conflict {"conflicted"} else {"connected"},
                    "mcp_ready":!conflict,"preferred_delivery_mode":preferred,"delivery_mode":"inbox",
                    "revision":revision,"automatic_wake_available":false,"native_agent_origin":false,
                    "live_ingress":false,"capabilities":{"structured_replies":true,"live_ingress":false,
                    "busy_message_queueing":false,"native_agent_origin":false},"pending_permissions":[]});
                let binding = rows.entry(peer).or_insert(item);
                if conflict {
                    binding["status"] = "conflicted".into();
                    binding["mcp_ready"] = false.into();
                    binding["connection_epoch"] = 0.into();
                    binding["review_id"] = Value::Null;
                    binding["error"] =
                        "Several connections claim this peer. Refresh before changing delivery."
                            .into();
                }
            }
        }
        service.require_active()?;
        result["profile_id"] = json!(service.publication.profile);
        result["published"] = true.into();
        result["items"] = Value::Array(rows.into_values().collect());
        Ok(result)
    }

    pub(in crate::peers) fn delivery(&self, chat: &str, msg: &Value) -> Result<Value> {
        let peer = identifier(&msg["peer_id"])?;
        let expected = msg["expected_delivery_mode"].as_str().unwrap_or_default();
        ensure!(
            matches!(expected, "inbox" | "agent_context_prompt")
                && matches!(
                    msg["delivery_mode"].as_str(),
                    Some("inbox" | "agent_context_prompt")
                ),
            failure("peer_delivery_mode_invalid", "Select a delivery mode.")
        );
        ensure!(
            msg["delivery_mode"] == "inbox",
            failure(
                "grok_wake_unavailable",
                "The native peer bridge supports inbox delivery only."
            )
        );
        let service = self.current()?.ok_or_else(unavailable)?;
        let live = service.live.lock().map_err(|_| unavailable())?;
        let now_at_open = now()?;
        let mut matches = live.iter().filter(|(_, lease)| {
            lease.owner.peer() == peer && lease.expires > now_at_open && lease.owner.live()
        });
        let (id, lease) = matches.next().ok_or_else(unavailable)?;
        ensure!(
            matches.next().is_none()
                && msg["expected_profile_id"] == service.publication.profile
                && msg["expected_connection_epoch"].as_i64() == Some(lease.epoch),
            unavailable()
        );
        let mut writer = service.peers.writer.lock().map_err(|_| unavailable())?;
        let tx = writer
            .as_mut()
            .ok_or_else(unavailable)?
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let time = now()?;
        ensure!(
            lease.expires > time && lease.checked(&tx, id, time)?["status"] == "active",
            unavailable()
        );
        let (current, prior) = preference(&tx, peer)?;
        let reviewed = review_id(&service, chat, peer, id, lease.epoch, prior);
        ensure!(
            current == "agent_context_prompt"
                && expected == current
                && msg["expected_revision"].as_i64() == Some(prior)
                && msg["expected_review_id"] == reviewed,
            failure(
                "peer_delivery_preference_changed",
                "The delivery preference changed. Refresh peer connections."
            )
        );
        let revision = store::tick(&tx)?;
        ensure!(revision > prior && tx.execute("UPDATE peer_delivery_preference SET mode='inbox',revision=?,updated_at=? WHERE peer_id=? AND mode=? AND revision=?",
                params![revision,time,peer,expected,prior])?==1, unavailable());
        service.require_active()?;
        ensure!(lease.owner.live() && lease.expires > now()?, unavailable());
        tx.commit().map_err(|_| Failure {
            code: "peer_request_failed",
            message: "Could not confirm peer delivery settings.".into(),
            commit_state: "unknown",
        })?;
        Ok(
            json!({"viewer_chat_id":chat,"peer_id":peer,"revision":revision,
            "connection_epoch":lease.epoch,"review_id":reviewed,"profile_id":service.publication.profile,
            "preferred_delivery_mode":"inbox","delivery_mode":"inbox","live_ingress":false,
            "native_agent_origin":false,"automatic_wake_available":false}),
        )
    }
}

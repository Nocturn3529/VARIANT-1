mod actions;
mod history;

use super::{field, manual, secret, Browser, Cancellation, Host, Peer, Request};
use crate::native::turn::Run;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

const DENIED: &str = "Browser tracing needs a fresh approval for this chat and turn.";
const TTL: Duration = Duration::from_secs(120);

pub(super) struct Grant {
    chat: String,
    id: String,
    review: String,
    owner: String,
    out: mpsc::Sender<Value>,
    nonce: String,
    workspace: (PathBuf, Value),
    expires: Instant,
    discard: Cancellation,
    stage: Stage,
    turn: Option<(String, String)>,
}

enum Stage {
    Armed,
    Recording {
        generation: u64,
        name: String,
    },
    Review {
        size: u64,
        digest: String,
        answer: Option<oneshot::Sender<bool>>,
    },
}

impl Grant {
    fn envelope(&self, closed: bool) -> Value {
        let (state, bytes, digest) = match &self.stage {
            Stage::Armed => ("armed", 0, ""),
            Stage::Recording { .. } => ("recording", 0, ""),
            Stage::Review { size, digest, .. } => ("awaiting_share", *size, digest.as_str()),
        };
        let (run, admission) = self
            .turn
            .as_ref()
            .filter(|_| state != "armed")
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .unwrap_or_default();
        let remaining = self
            .expires
            .saturating_duration_since(Instant::now())
            .as_millis()
            .clamp(1, 120000) as u64;
        json!({
            "chat_id":self.chat,"trace_id":self.id,"review_id":self.review,
            "run_id":run,"admission_id":admission,"requires_share":true,
            "state":if closed {"closed"} else {state},
            "bytes":if closed {0} else {bytes},"sha256":if closed {""} else {digest},
            "remaining_ms":if closed {0} else {remaining}
        })
    }

    fn notify(&self, closed: bool) -> Result<()> {
        let mut msg = self.envelope(closed);
        msg["type"] = "browser:trace:status".into();
        self.out.try_send(msg).map_err(|_| anyhow::anyhow!(DENIED))
    }

    fn advance(&mut self, stage: Stage, browser: &Browser) -> Result<()> {
        self.review = secret()?;
        self.stage = stage;
        self.expires = Instant::now() + TTL;
        self.expire_later(browser);
        self.notify(false)
    }

    fn expire_later(&self, browser: &Browser) {
        let expires = self.expires;
        let pending = self.review.clone();
        let host = Arc::downgrade(&browser.inside);
        tokio::spawn(async move {
            tokio::time::sleep_until(expires).await;
            if let Some(host) = host.upgrade() {
                let mut host = host.lock().unwrap();
                if host.trace.as_ref().is_some_and(|g| g.review == pending) {
                    host.trace = None;
                }
            }
        });
    }

    fn same_run(&self, run: &Run) -> bool {
        self.turn
            .as_ref()
            .is_some_and(|(id, admission)| id == &run.id && admission == &run.admission)
            && run.owner == self.owner
            && !run.ticket.is_empty()
            && !run.finalizing
            && !*run.cancel.borrow()
            && run.out.same_channel(&self.out)
    }

    fn current(&self) -> bool {
        !self.discard.is_cancelled() && !self.out.is_closed() && self.expires > Instant::now()
    }

    fn permits(&self, request: &Request<'_>) -> bool {
        let call = request.call;
        let work = &self.workspace.1["work_scope"];
        self.current()
            && self.chat == call.chat_id
            && self.workspace.0 == call.cwd
            && self
                .turn
                .as_ref()
                .is_some_and(|(run, _)| run == &call.run_id)
            && self.workspace.1["workspace_root_ids"] == call.workspace_root_ids
            && work["workspace_revision"] == call.workspace_revision
            && [
                "chat_id",
                "conversation_id",
                "branch_id",
                "workspace_revision",
            ]
            .iter()
            .all(|key| work[*key] == call.owner["scope"][*key])
            && request
                .binding
                .as_ref()
                .is_some_and(|binding| binding.nonce == self.nonce)
    }

    fn matches(&self, msg: &Value, active: Option<&Run>) -> bool {
        if !self.current()
            || !msg.as_object().is_some_and(|fields| {
                fields.keys().all(|key| match key.as_str() {
                    "type" | "request_id" | "chat_id" | "trace_id" | "review_id" | "run_id"
                    | "admission_id" | "share" => true,
                    "bytes" | "sha256" => msg["share"] == true,
                    _ => false,
                })
            })
            || msg["review_id"] != self.review
            || msg["trace_id"] != self.id
            || msg["chat_id"] != self.chat
            || !msg["share"].is_boolean()
        {
            return false;
        }
        if matches!(self.stage, Stage::Armed) {
            return msg["share"] == false
                && ["run_id", "admission_id"]
                    .iter()
                    .all(|k| msg.get(*k).is_none_or(|v| v == ""));
        }
        let Some(run) = active.filter(|run| self.same_run(run)) else {
            return false;
        };
        if msg["run_id"] != run.id || msg["admission_id"] != run.admission {
            return false;
        }
        if msg["share"] == false {
            return true;
        }
        matches!(&self.stage,Stage::Review{size,digest,answer}
            if msg["bytes"]==*size && msg["sha256"]==*digest && answer.as_ref().is_some_and(|a|!a.is_closed()))
    }
}

impl Drop for Grant {
    fn drop(&mut self) {
        self.discard.cancel();
        let _ = self.notify(true);
    }
}

impl Host {
    pub(super) fn revoke_trace(&mut self, chat: &str, run: Option<&str>) {
        if self.trace.as_ref().is_some_and(|g| {
            g.chat == chat && run.is_none_or(|id| g.turn.as_ref().is_some_and(|(r, _)| r == id))
        }) {
            self.trace = None;
        }
    }
}

impl Browser {
    pub(super) fn trace_owner(&self, peer: &Peer, msg: &Value) -> bool {
        let host = self.inside.lock().unwrap();
        peer.pinned.is_none()
            && manual::owned(&host, peer)
            && !peer.viewed.is_empty()
            && msg["chat_id"] == peer.viewed
            && msg["scope"] == "chat"
            && msg["confirmed"] == true
            && msg["selection"]["mode"] == "managed"
            && manual::request_id(field(msg, "request_id"))
            && !host.choices.contains_key(&peer.viewed)
            && self.journal.get().is_some()
    }

    pub(super) async fn arm_trace(
        &self,
        peer: &Peer,
        workspace: (PathBuf, Value),
    ) -> Result<Value> {
        let chat = &peer.viewed;
        let (_, grant) = self.binding(chat).await?;
        let grant = grant
            .filter(|grant| grant.selection["mode"] == "managed")
            .context(DENIED)?;
        let mut host = self.inside.lock().unwrap();
        ensure!(manual::owned(&host, peer) && host.trace.is_none(), DENIED);
        let trace = Grant {
            chat: chat.clone(),
            owner: peer.id.clone(),
            out: peer.out.clone(),
            id: secret()?,
            review: secret()?,
            nonce: grant.nonce,
            workspace,
            expires: Instant::now() + TTL,
            discard: Cancellation::default(),
            turn: None,
            stage: Stage::Armed,
        };
        let status = trace.envelope(false);
        trace.expire_later(self);
        host.trace = Some(trace);
        Ok(status)
    }

    pub(in crate::native) fn trace_admitted(&self, chat: &str, run: &Run, direct: bool) {
        let mut host = self.inside.lock().unwrap();
        let viewed = host.viewed == chat && run.owner == host.owner;
        let Some(trace) = host.trace.as_mut().filter(|g| g.chat == chat) else {
            return;
        };
        if !direct
            || !viewed
            || !trace.current()
            || trace.owner != run.owner
            || trace.turn.is_some()
        {
            host.trace = None;
            return;
        }
        trace.turn = Some((run.id.clone(), run.admission.clone()));
        let id = trace.id.clone();
        let stop = trace.discard.clone();
        let mut cancelled = run.cancel.subscribe();
        let weak = Arc::downgrade(&self.inside);
        tokio::spawn(async move {
            tokio::select! {
                _=stop.cancelled()=>return,
                _=cancelled.wait_for(|v|*v)=>(),
            }
            if let Some(host) = weak.upgrade() {
                let mut host = host.lock().unwrap();
                if host.trace.as_ref().is_some_and(|g| g.id == id) {
                    host.trace = None;
                }
            }
        });
    }

    pub(in crate::native) async fn trace_decision(&self, peer: &Peer, msg: &Value) -> Result<()> {
        let slot = tokio::time::timeout(Duration::from_secs(5), peer.out.reserve()).await??;
        let mut ack = json!({"type":"browser:trace:ack","accepted":false,
            "chat_id":field(msg,"chat_id"),"request_id":field(msg,"request_id"),
            "trace_id":field(msg,"trace_id"),"review_id":field(msg,"review_id")});
        let active = self.runs.lock().unwrap();
        let mut host = self.inside.lock().unwrap();
        let accepted = peer.pinned.is_none()
            && manual::owned(&host, peer)
            && msg["chat_id"] == peer.viewed
            && manual::request_id(field(msg, "request_id"))
            && host.trace.as_ref().is_some_and(|grant| {
                grant.owner == peer.id && grant.matches(msg, active.get(&peer.viewed))
            });
        ack["accepted"] = accepted.into();
        slot.send(ack);
        if accepted {
            if let Some(mut grant) = host.trace.take() {
                if let Stage::Review { answer, .. } = &mut grant.stage {
                    if let Some(channel) = answer.take() {
                        let _ = channel.send(msg["share"] == true);
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_review_deadline_never_depends_on_the_timer_being_scheduled() {
        let (out, rx) = mpsc::channel(4);
        let mut grant = Grant {
            chat: "test-chat".into(),
            id: "0".repeat(48),
            review: "1".repeat(48),
            owner: "local".into(),
            out,
            nonce: "selected".into(),
            workspace: (PathBuf::new(), Value::Null),
            expires: Instant::now() + TTL,
            discard: Cancellation::default(),
            stage: Stage::Armed,
            turn: None,
        };
        let request = json!({"type":"browser:trace:decision","request_id":"test",
            "chat_id":grant.chat,"trace_id":grant.id,"review_id":grant.review,"share":false});
        assert!(grant.matches(&request, None));
        grant.expires = Instant::now();
        assert!(!grant.matches(&request, None));
        grant.expires = Instant::now() + TTL;
        drop(rx);
        assert!(!grant.matches(&request, None));
    }
}

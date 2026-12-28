use super::{field, send, Playback, Review, Ticket, STALE};
use crate::native::{request_uuid_v4, windows, Native, Peer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Weak};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

const READ: &str = "speech:reply:review";
const CANCEL: &str = "speech:reply:cancel";

fn identity(msg: &Value, chat: &str) -> Result<(String, String)> {
    let node = field(msg, "node_id");
    let hash = field(msg, "text_sha256");
    let fields = match field(msg, "type") {
        READ => 5,
        CANCEL => 6,
        "speech:reply" => 8,
        _ => anyhow::bail!(STALE),
    };
    ensure!(
        msg.as_object().is_some_and(|m| m.len() == fields)
            && !chat.is_empty()
            && msg["session_id"] == chat
            && msg["type"] == field(msg, "type")
            && msg["request_id"] == field(msg, "request_id")
            && request_uuid_v4(field(msg, "request_id"))
            && msg["node_id"] == node
            && msg["text_sha256"] == hash
            && (msg["type"] == READ
                || msg["expected_revision"]
                    .as_str()
                    .is_some_and(|s| s.len() == 64
                        && s.bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())))
            && !node.is_empty()
            && node.chars().count() <= 256
            && !node.chars().any(char::is_control)
            && hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        STALE
    );
    Ok((node.to_owned(), hash.to_owned()))
}

pub(super) fn receipt(msg: &Value, status: &str) -> Value {
    let event = if msg["type"] == READ {
        "speech:reply:reviewed"
    } else {
        "speech:reply:result"
    };
    let mut value = json!({"type":event, "request_id":field(msg,"request_id"),
        "session_id":field(msg,"session_id"), "node_id":field(msg,"node_id"),
        "text_sha256":field(msg,"text_sha256"), "ok":status!="unavailable","status":status});
    if msg["type"] != READ {
        value["expected_revision"] = field(msg, "expected_revision").into();
    }
    value
}

fn check_text(text: String, hash: &str) -> Result<Zeroizing<String>> {
    let text = Zeroizing::new(text);
    ensure!(
        format!("{:x}", Sha256::digest(text.as_bytes())) == hash,
        STALE
    );
    Ok(text)
}

impl Review {
    fn reply_decision(
        &self,
        msg: &Value,
        scope: &Weak<()>,
        identity: &(String, String),
    ) -> Result<Ticket> {
        let ticket = self.take(msg)?;
        ensure!(
            ticket.reply.as_ref() == Some(identity)
                && ticket.scope.ptr_eq(scope)
                && ticket.request != msg["request_id"]
                && msg["expected_revision"] == ticket.id
                && msg["type"] == "speech:reply",
            STALE
        );
        let mut choice = ticket.sample.clone().context(STALE)?;
        let fields = choice.as_object_mut().context(STALE)?;
        fields.remove("schema");
        fields.remove("text");
        ensure!(msg["choice"] == choice, STALE);
        Ok(ticket)
    }
}

impl Native {
    pub(in crate::native) async fn reviewed_reply(&self, peer: &Peer, msg: &Value) -> Result<()> {
        let response = match self.try_reply(peer, msg).await {
            Ok(Some(value)) => value,
            Ok(None) => return Ok(()),
            Err(_) => receipt(msg, "unavailable"),
        };
        send(&peer.out, response).await
    }

    async fn try_reply(&self, peer: &Peer, msg: &Value) -> Result<Option<Value>> {
        let chat = &peer.viewed;
        let owner = &peer.id;
        let session = &peer.speech.0;
        ensure!(
            !self.trial && peer.pinned.is_none() && !peer.out.is_closed(),
            STALE
        );
        let pair = identity(msg, chat)?;
        let scope = self.review_scope(chat, owner).context(STALE)?;
        if msg["type"] == CANCEL {
            let playback = session
                .review
                .playing
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take_if(|p| p.ticket.scope.ptr_eq(&scope) && p.matches(msg));
            return Ok(playback.map(|_| receipt(msg, "cancelled")));
        }
        let ticket = if msg["type"] == READ {
            session.review.clear();
            None
        } else {
            Some(session.review.reply_decision(msg, &scope, &pair)?)
        };
        ensure!(
            windows::inline(&self.listeners.lock().unwrap(), chat, owner),
            STALE
        );
        ensure!(self.interactive_chat(chat).await, STALE);
        if ticket.is_none() {
            session.review.speech.discover_engines().await?;
        }
        let _claim = self.claim_window(chat, owner).context(STALE)?;
        let id = chat.clone();
        let node = pair.0.clone();
        let text = self
            .db(move |store| store.saved_assistant_text(&id, &node))
            .await?;
        let text = check_text(text, &pair.1)?;
        ensure!(
            !peer.out.is_closed()
                && !*self.stopping.borrow()
                && self
                    .review_scope(chat, owner)
                    .is_some_and(|other| scope.ptr_eq(&other))
                && windows::inline(&self.listeners.lock().unwrap(), chat, owner),
            STALE
        );
        let request = field(msg, "request_id").to_owned();
        if let Some(ticket) = ticket {
            let (cancel, stop) = oneshot::channel();
            let ticket = Arc::new(ticket);
            let playing = Playback {
                request,
                ticket: ticket.clone(),
                _stop: cancel,
            };
            *session
                .review
                .playing
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(playing);
            tokio::spawn(session.clone().play(ticket, msg.clone(), stop, Some(text)));
            return Ok(None);
        }
        let session = session.clone();
        let chat = chat.clone();
        let (revision, voice) = tokio::task::spawn_blocking(move || {
            session
                .review
                .issue_for(&chat, &request, scope, true, Some(pair), None)
        })
        .await??;
        ensure!(voice["sample"].is_object(), STALE);
        let mut response = receipt(msg, "review");
        response["revision"] = revision.into();
        response["voice"] = voice;
        Ok(Some(response))
    }
}

#[cfg(test)]
mod tests;

mod offer;
#[cfg(test)]
mod tests;
mod unique;

use super::{
    monitor::Attached, secret, Context, Instant, Mutex, Native, Peer, Result, Route, Value,
    LIFETIME,
};
use anyhow::ensure;
use offer::Offer;
use serde_json::json;
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::sync::oneshot;

#[derive(Clone, Default)]
pub(super) struct Inbox(Arc<Mutex<Option<Request>>>);

struct Request {
    offer: Offer,
    key: String,
    until: Instant,
    answer: Option<Delivery>,
}

pub(super) struct Delivery {
    pub payload: Vec<u8>,
    pub until: Instant,
    pub done: oneshot::Sender<()>,
}

impl Inbox {
    pub fn receive(
        &self,
        route: &Route,
        line: &[u8],
        row: &Value,
        seen: &mut HashSet<Value>,
    ) -> Result<()> {
        ensure!(line.len() <= 32768, "permission request too large");
        serde_json::from_slice::<unique::Unambiguous>(line)?;
        let offer = Offer::parse(row, &route.session)?;
        ensure!(
            seen.len() < 1024 && seen.insert(offer.rpc.clone()),
            "repeated request"
        );
        let mut slot = self.0.lock().ok().context("controller unavailable")?;
        ensure!(slot.is_none(), "already waiting");
        *slot = Some(Request {
            offer,
            key: secret()?,
            until: Instant::now() + LIFETIME,
            answer: None,
        });
        Ok(())
    }

    pub fn next(&self) -> Result<Option<Delivery>> {
        let mut slot = self.0.lock().ok().context("controller unavailable")?;
        let Some(request) = slot.as_mut() else {
            return Ok(None);
        };
        ensure!(Instant::now() < request.until, "review expired");
        let answer = request.answer.take();
        if answer.is_some() {
            *slot = None;
        }
        Ok(answer)
    }
}

impl Attached {
    pub(super) fn permissions(&self) -> Value {
        let Ok(guard) = self.inbox.0.lock() else {
            return json!([]);
        };
        let Some(item) = guard.as_ref() else {
            return json!([]);
        };
        let expires = item
            .until
            .saturating_duration_since(Instant::now())
            .as_millis();
        if expires == 0 || item.answer.is_some() || !self.live() {
            return json!([]);
        }
        let r = &self.route;
        json!([{"binding_id":r.binding(),"session_id":r.session,"controller_id":self.id,
            "connection_epoch":r.epoch,"permission_id":item.key,"expires_in_ms":expires,
            "tool_call":item.offer.tool.as_str(),"options":item.offer.options}])
    }

    fn decide(&self, chat: &str, msg: &Value) -> Result<(Value, oneshot::Receiver<()>)> {
        let r = &self.route;
        ensure!(
            self.live()
                && msg.as_object().is_some_and(|m| m.len() == 10)
                && msg["request_id"]
                    .as_str()
                    .is_some_and(super::super::sessions::id)
                && msg["confirmed"] == true
                && msg["chat_id"] == chat
                && r.chat == chat
                && msg["binding_id"] == r.binding()
                && msg["expected_connection_epoch"] == r.epoch
                && msg["expected_profile_id"] == r.profile
                && msg["expected_controller_id"] == self.id,
            "wrong connection"
        );
        let mut slot = self.inbox.0.lock().ok().context("controller unavailable")?;
        let pending = slot.as_mut().context("no permission request")?;
        let option = &msg["option_id"];
        ensure!(
            pending.answer.is_none()
                && pending.until > Instant::now()
                && pending.key == msg["permission_id"]
                && pending
                    .offer
                    .options
                    .iter()
                    .any(|v| v["optionId"] == *option),
            "expired or invalid choice"
        );
        let mut payload = serde_json::to_vec(&json!({"jsonrpc":"2.0","id":pending.offer.rpc,
            "result":{"outcome":{"outcome":"selected","optionId":option}}}))?;
        payload.push(b'\n');
        let (done, received) = oneshot::channel();
        pending.answer = Some(Delivery {
            payload,
            until: pending.until.min(Instant::now() + Duration::from_secs(3)),
            done,
        });
        Ok((
            json!({"viewer_chat_id":chat,"profile_id":r.profile,"binding_id":r.binding(),
            "session_id":r.session, "connection_epoch":r.epoch, "controller_id":self.id,
            "permission_id":pending.key,"option_id":option,"accepted":true}),
            received,
        ))
    }
}

impl Native {
    pub(in crate::native) async fn grok_permission(&self, peer: &mut Peer, msg: &Value) -> Value {
        let mut reply = json!({"type":"peers:result","operation":"grok:permission","chat_id":peer.viewed,
            "request_id":super::field(msg,"request_id"),"ok":false});
        let panel = &mut peer.grok_control;
        panel.review = None;
        panel.reap();
        let decision = panel
            .active
            .as_ref()
            .context("no controller")
            .and_then(|active| active.decide(&peer.viewed, msg));
        match decision {
            Ok((result, receipt)) => {
                if matches!(
                    tokio::time::timeout(Duration::from_secs(4), receipt).await,
                    Ok(Ok(()))
                ) {
                    reply["result"] = result;
                    reply["ok"] = true.into();
                } else {
                    panel.active = None;
                    reply["error"] = json!({"code":"grok_permission_unconfirmed","commit_state":"unknown",
                        "message":"Delivery was not confirmed. Check the Grok session before taking another action."});
                }
            }
            Err(_) => {
                reply["error"] = json!({"code":"grok_permission_stale","commit_state":"not_committed",
                "message":"Refresh the bridge and check the current permission request."})
            }
        }
        reply
    }
}

mod preview;

use crate::deck::Deck;
use preview::{Preview, digest, token};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(PartialEq, Eq)]
struct Identity {
    request: String,
    approval: String,
    digest: String,
    chat: String,
    run: String,
    admission: String,
}

impl Identity {
    fn read(frame: &Value) -> Option<Self> {
        let preview = &frame["preview"];
        let approval = token(&preview["approval_id"])?;
        let hash = token(&preview["preview_digest"])?;
        if approval.strip_prefix("patch_")?.trim().is_empty() || !digest(hash) {
            return None;
        }
        Some(Self {
            request: token(&frame["request_id"])?.into(),
            chat: token(&frame["chat_id"])?.into(),
            run: token(&frame["run_id"])?.into(),
            admission: token(&frame["admission_id"])?.into(),
            approval: approval.into(),
            digest: hash.into(),
        })
    }

    fn response(&self, approved: bool) -> Value {
        json!({"type":"patch:review:response","request_id":self.request,
            "chat_id":self.chat,"run_id":self.run,"admission_id":self.admission,
            "approval_id":self.approval,"preview_digest":self.digest,"approved":approved})
    }

    fn matches(&self, deck: &Deck) -> bool {
        deck.ready()
            && deck.active == self.chat
            && deck
                .current()
                .is_some_and(|c| c.active_turn(&self.run, &self.admission))
    }
}

pub struct Request {
    key: Identity,
    root: String,
    pub expires: Instant,
    pub preview: Preview,
    pub index: usize,
    viewed: Vec<bool>,
}

impl Request {
    pub fn id(&self) -> &str {
        &self.key.request
    }

    pub fn mark_viewed(&mut self) {
        self.viewed[self.index] = true;
    }

    pub fn ready(&self) -> bool {
        self.viewed.iter().all(|seen| *seen)
    }

    fn matches(&self, deck: &Deck, now: Instant) -> bool {
        self.expires > now
            && self.key.matches(deck)
            && project(deck) == Some(self.root.as_str())
            && deck
                .current()
                .and_then(|c| c.generation)
                .is_none_or(|g| g == self.preview.generation)
    }
}

fn project(deck: &Deck) -> Option<&str> {
    deck.sessions
        .iter()
        .find(|s| s.id == deck.active && !s.archived)
        .map(|s| s.root.as_str())
}

struct Receipt {
    request: String,
    chat: String,
    expires: Instant,
}

#[derive(Default)]
pub struct Reviews {
    epoch: u64,
    registering: Option<String>,
    pub pending: Option<Request>,
    sent: Option<Receipt>,
    requests: HashSet<String>,
    approvals: HashSet<String>,
}

impl Reviews {
    pub fn register(&mut self, deck: &mut Deck) -> Value {
        self.disconnect(deck);
        let key = Uuid::new_v4().to_string();
        self.registering = Some(key.clone());
        self.epoch = deck.epoch;
        json!({"type":"patch:review:register","request_id":key})
    }

    pub fn disconnect(&mut self, deck: &mut Deck) {
        self.epoch = 0;
        self.registering = None;
        self.pending = None;
        self.unknown(deck);
    }

    fn unknown(&mut self, deck: &mut Deck) {
        if let Some(receipt) = self.sent.take()
            && let Some(chat) = deck.chats.get_mut(&receipt.chat)
        {
            chat.notice =
                "Patch approval wasn’t confirmed. Check the files before retrying.".into();
        }
    }

    pub fn waiting(&self) -> bool {
        self.pending.is_some() || self.sent.is_some()
    }

    pub fn failed(&mut self, deck: &mut Deck, msg: &Value) -> bool {
        match msg["type"].as_str() {
            Some("patch:review:register") => self.disconnect(deck),
            Some("patch:review:response") => {
                if self
                    .sent
                    .as_ref()
                    .is_some_and(|s| msg["request_id"] == s.request)
                {
                    self.unknown(deck);
                }
            }
            _ => return false,
        }
        true
    }

    pub fn tick(&mut self, deck: &mut Deck, now: Instant) -> Option<Value> {
        if self.sent.as_ref().is_some_and(|s| now >= s.expires) {
            self.unknown(deck);
        }
        if self.pending.as_ref().is_some_and(|p| !p.matches(deck, now)) {
            return self.decide(deck, false, now);
        }
        None
    }

    pub fn decide(&mut self, deck: &Deck, approve: bool, now: Instant) -> Option<Value> {
        let p = self.pending.take()?;
        if self.epoch == 0 || self.epoch != deck.epoch {
            return None;
        }
        let approved = approve && p.ready() && p.matches(deck, now);
        if approved {
            self.sent = Some(Receipt {
                request: p.key.request.clone(),
                chat: p.key.chat.clone(),
                expires: now + Duration::from_secs(10),
            });
        }
        Some(p.key.response(approved))
    }

    pub fn receive(&mut self, deck: &mut Deck, mut msg: Value, now: Instant) -> Option<Value> {
        let id = token(&msg["request_id"])?;
        if self.epoch == 0 || self.epoch != deck.epoch {
            return None;
        }
        match msg["type"].as_str()? {
            "patch:review:registered" if self.registering.as_deref() == Some(id) => {
                self.registering = None;
                if msg["ok"] != true {
                    self.disconnect(deck);
                }
            }
            "patch:review:closed" => {
                if self
                    .pending
                    .as_ref()
                    .is_some_and(|p| p.key.request == id && p.key.chat == msg["chat_id"])
                {
                    self.pending = None;
                }
            }
            "patch:review:ack" => {
                if self.sent.as_ref().is_some_and(|s| {
                    s.request == id && msg.get("chat_id").is_none_or(|owner| owner == &s.chat)
                }) {
                    if msg["accepted"] == true && msg["approved"] == true {
                        self.sent = None;
                    } else {
                        self.unknown(deck);
                    }
                }
            }
            "patch:review:request" => {
                let key = Identity::read(&msg)?;
                if !self.requests.insert(key.request.clone()) {
                    if self
                        .pending
                        .as_ref()
                        .is_some_and(|p| p.key.request == key.request && p.key != key)
                    {
                        return self.decide(deck, false, now);
                    }
                    return None;
                }
                let reject = || Some(key.response(false));
                if !self.approvals.insert(key.approval.clone())
                    || self.registering.is_some()
                    || self.waiting()
                    || !key.matches(deck)
                {
                    return reject();
                }
                let Some(ms) = msg["remaining_ms"].as_u64().filter(|v| *v > 0) else {
                    return reject();
                };
                let Some(root) = project(deck) else {
                    return reject();
                };
                let Some(preview) = Preview::parse(msg["preview"].take(), &key) else {
                    if let Some(chat) = deck.chats.get_mut(&key.chat) {
                        chat.notice =
                            "Declined a file change because its preview could not be verified."
                                .into();
                    }
                    return reject();
                };
                let p = Request {
                    key,
                    root: root.into(),
                    expires: now + Duration::from_millis(ms.min(120_000)),
                    viewed: vec![false; preview.files.len()],
                    preview,
                    index: 0,
                };
                if !p.matches(deck, now) {
                    return Some(p.key.response(false));
                }
                self.pending = Some(p);
            }
            _ => {}
        }
        None
    }
}

#[cfg(test)]
pub(crate) mod tests;

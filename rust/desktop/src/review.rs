mod computer;
mod preview;
pub(crate) use computer::Operation;
#[cfg(test)]
pub(crate) use computer::tests::pending as computer_fixture;
pub(crate) use preview::sha256;

use crate::deck::Deck;
use preview::{Preview, digest, token};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(PartialEq, Eq)]
pub(crate) struct Identity {
    channel: &'static str,
    request: String,
    approval: String,
    digest: String,
    chat: String,
    run: String,
    admission: String,
}

impl Identity {
    fn read(frame: &Value, channel: &'static str) -> Option<Self> {
        let preview = &frame["preview"];
        let approval = token(&preview["approval_id"])?;
        let hash = token(&preview["preview_digest"])?;
        if !digest(hash) {
            return None;
        }
        Some(Self {
            channel,
            request: token(&frame["request_id"])?.into(),
            chat: token(&frame["chat_id"])?.into(),
            run: token(&frame["run_id"])?.into(),
            admission: token(&frame["admission_id"])?.into(),
            approval: approval.into(),
            digest: hash.into(),
        })
    }

    fn response(&self, approved: bool) -> Value {
        json!({"type":format!("{}:review:response",self.channel),"request_id":self.request,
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

pub(crate) trait Proposal: Sized {
    const CHANNEL: &'static str;
    const UNKNOWN: &'static str;
    const INVALID: &'static str;
    fn read(value: Value, key: &Identity) -> Option<Self>;
    fn generation(&self) -> u64;
    fn operation_id(&self) -> Option<&str> {
        None
    }
    fn count(&self) -> usize {
        1
    }
}
impl Proposal for Preview {
    const CHANNEL: &'static str = "patch";
    const UNKNOWN: &'static str =
        "Patch approval wasn’t confirmed. Check the files before retrying.";
    const INVALID: &'static str =
        "Declined a file change because its preview could not be verified.";
    fn read(value: Value, key: &Identity) -> Option<Self> {
        if key.approval.strip_prefix("patch_")?.trim().is_empty() {
            return None;
        }
        Self::parse(value, key)
    }
    fn generation(&self) -> u64 {
        self.generation
    }
    fn count(&self) -> usize {
        self.files.len()
    }
}

pub struct Request<T = Preview> {
    key: Identity,
    root: String,
    ticket: Option<String>,
    pub expires: Instant,
    pub preview: T,
    pub index: usize,
    viewed: Vec<bool>,
}

impl<T: Proposal> Request<T> {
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
            && self.ticket.as_ref().is_none_or(|ticket| {
                !ticket.is_empty()
                    && deck
                        .current()
                        .and_then(|c| c.pending.as_ref())
                        .is_some_and(|t| t.ticket == *ticket)
            })
            && deck
                .current()
                .and_then(|c| c.generation)
                .is_none_or(|g| g == self.preview.generation())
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

pub type Reviews = Queue<Preview>;
pub type ComputerReviews = Queue<Operation>;

pub struct Queue<T> {
    epoch: u64,
    registering: Option<String>,
    pub pending: Option<Request<T>>,
    sent: Option<Receipt>,
    requests: HashSet<String>,
    approvals: HashSet<String>,
    operations: HashSet<String>,
}

impl<T> Default for Queue<T> {
    fn default() -> Self {
        Self {
            epoch: 0,
            registering: None,
            pending: None,
            sent: None,
            requests: HashSet::new(),
            approvals: HashSet::new(),
            operations: HashSet::new(),
        }
    }
}

impl<T: Proposal> Queue<T> {
    pub fn register(&mut self, deck: &mut Deck) -> Value {
        self.disconnect(deck);
        let key = Uuid::new_v4().to_string();
        self.registering = Some(key.clone());
        self.epoch = deck.epoch;
        json!({"type":format!("{}:review:register",T::CHANNEL),"request_id":key})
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
            chat.notice = T::UNKNOWN.into();
        }
    }

    pub fn waiting(&self) -> bool {
        self.pending.is_some() || self.sent.is_some()
    }

    pub fn failed(&mut self, deck: &mut Deck, msg: &Value) -> bool {
        if msg["type"] == "error" {
            if self
                .registering
                .as_ref()
                .is_some_and(|id| msg["request_id"] == *id)
            {
                self.disconnect(deck);
                return true;
            }
            return false;
        }
        let Some((channel, kind)) = msg["type"].as_str().and_then(|s| s.split_once(":review:"))
        else {
            return false;
        };
        if channel != T::CHANNEL {
            return false;
        }
        match kind {
            "register" => self.disconnect(deck),
            "response" => {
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
        let (channel, kind) = msg["type"].as_str()?.split_once(":review:")?;
        if channel != T::CHANNEL {
            return None;
        }
        match kind {
            "registered" if self.registering.as_deref() == Some(id) => {
                self.registering = None;
                if msg["ok"] != true {
                    self.disconnect(deck);
                }
            }
            "closed" => {
                if self
                    .pending
                    .as_ref()
                    .is_some_and(|p| p.key.request == id && p.key.chat == msg["chat_id"])
                {
                    self.pending = None;
                }
            }
            "ack" => {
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
            "request" => {
                let key = Identity::read(&msg, T::CHANNEL)?;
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
                let Some(preview) = T::read(msg["preview"].take(), &key) else {
                    if let Some(chat) = deck.chats.get_mut(&key.chat) {
                        chat.notice = T::INVALID.into();
                    }
                    return reject();
                };
                if let Some(operation) = preview.operation_id()
                    && !self.operations.insert(operation.into())
                {
                    return reject();
                }
                let p = Request {
                    key,
                    root: root.into(),
                    ticket: if T::CHANNEL == "desktop" {
                        Some(deck.current()?.pending.as_ref()?.ticket.clone())
                    } else {
                        None
                    },
                    expires: now + Duration::from_millis(ms.min(120_000)),
                    viewed: vec![false; preview.count()],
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

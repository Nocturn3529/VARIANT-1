mod data;
use crate::deck::Deck;
pub use data::{Connection, Data};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

const PAGE: usize = 20;
const INVALID: &str = "Couldn’t verify this page. Refresh to try again.";
const UNKNOWN: &str =
    "The delivery change wasn’t confirmed. Refresh to check the saved preference.";
const REVIEW: Duration = Duration::from_secs(30);

#[derive(Clone, PartialEq, Eq)]
pub enum Query {
    Inbox { before: u64 },
    Directory { offset: u64, search: String },
    History { peer: String, after: u64 },
    Bridge,
}

impl Query {
    pub fn inbox() -> Self {
        Self::Inbox { before: 0 }
    }
    pub fn directory(search: &str) -> Self {
        Self::Directory {
            offset: 0,
            search: search.trim().into(),
        }
    }
    pub fn history(peer: &str) -> Self {
        Self::History {
            peer: peer.to_owned(),
            after: 0,
        }
    }

    fn operation(&self) -> &'static str {
        match self {
            Self::Inbox { .. } => "inbox",
            Self::Directory { .. } => "list",
            Self::History { .. } => "history",
            Self::Bridge => "grok:status",
        }
    }

    fn command(&self, owner: &str, id: &str) -> Value {
        let mut msg = match self {
            Self::Inbox { before } => {
                json!({"direction":"incoming","newest":true,"limit":PAGE,"before":before})
            }
            Self::Directory { offset, search } => {
                json!({"limit":PAGE,"offset":offset,"query":search})
            }
            Self::History { peer, after } => {
                json!({"other_peer_id":peer,"after":after,"limit":PAGE+1})
            }
            Self::Bridge => json!({}),
        };
        msg["type"] = format!("peers:{}", self.operation()).into();
        msg["chat_id"] = owner.into();
        msg["request_id"] = id.into();
        msg
    }
}

pub enum Action {
    Show(Query),
    Refresh,
    Back,
    Next,
    Review(usize),
    Cancel,
    Confirm,
}

struct Pending {
    id: String,
    until: Instant,
    change: Option<Connection>,
}

impl Pending {
    fn new(now: Instant) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            until: now + Duration::from_secs(15),
            change: None,
        }
    }

    fn error(&self) -> &'static str {
        if self.change.is_some() {
            UNKNOWN
        } else {
            INVALID
        }
    }
}

pub struct Panel {
    epoch: u64,
    chat: String,
    pending: Option<Pending>,
    review: Option<(usize, Instant)>,
    bridge_until: Option<Instant>,
    pub page: Query,
    pub data: Option<Data>,
    pub search: String,
    pub back: Vec<Query>,
    pub next: Option<Query>,
    pub changed: bool,
    pub notice: &'static str,
    pub serial: u64,
    pub expanded: Option<u64>,
}

impl Panel {
    pub fn open(deck: &Deck, now: Instant) -> Option<(Box<Self>, Value)> {
        if !deck.ready() || deck.active.is_empty() {
            return None;
        }
        let mut panel = Box::new(Self {
            epoch: deck.epoch,
            chat: deck.active.clone(),
            pending: None,
            review: None,
            bridge_until: None,
            page: Query::inbox(),
            data: None,
            search: String::new(),
            back: Vec::new(),
            next: None,
            changed: false,
            notice: "",
            serial: 0,
            expanded: None,
        });
        let command = panel.read(now);
        Some((panel, command))
    }

    pub fn active(&self, deck: &Deck) -> bool {
        self.epoch > 0 && deck.epoch == self.epoch && self.chat == deck.active && deck.ready()
    }

    pub fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    pub fn saving(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| p.change.is_some())
    }

    fn reset(&mut self, notice: &'static str) {
        self.pending = None;
        self.review = None;
        self.bridge_until = None;
        self.data = None;
        self.next = None;
        self.notice = notice;
        self.expanded = None;
        self.serial = self.serial.wrapping_add(1);
    }

    fn read(&mut self, now: Instant) -> Value {
        self.reset("");
        self.changed = false;
        let pending = Pending::new(now);
        let request = self.page.command(&self.chat, &pending.id);
        self.pending = Some(pending);
        request
    }

    pub fn reviewing(&self) -> Option<(&Connection, Instant)> {
        let (index, deadline) = self.review?;
        let Data::Bridge(page) = self.data.as_ref()? else {
            return None;
        };
        Some((page.rows.get(index)?, deadline))
    }

    pub fn tick(&mut self, deck: &Deck, now: Instant) {
        if self.epoch == 0 {
            return;
        }
        if !self.active(deck) {
            self.page = Query::inbox();
            self.changed = false;
            self.reset("Reopen Peers in the active chat.");
            self.back.clear();
            self.search.clear();
            self.epoch = 0;
        } else if let Some(p) = &self.pending
            && now >= p.until
        {
            self.reset(p.error());
        } else if self.bridge_until.is_some_and(|end| now >= end) {
            self.reset("The connection details expired. Refresh before reviewing delivery.");
        }
    }

    pub fn act(&mut self, deck: &Deck, action: Action, now: Instant) -> Option<Value> {
        self.tick(deck, now);
        if !self.active(deck) || self.waiting() {
            return None;
        }
        if let Some((index, until)) = self.review {
            match action {
                Action::Cancel => {
                    self.review = None;
                    self.serial = self.serial.wrapping_add(1);
                    return None;
                }
                Action::Confirm if now < until => {
                    let Some(Data::Bridge(mut bridge)) = self.data.take() else {
                        return None;
                    };
                    let row = bridge.rows.swap_remove(index);
                    let mut pending = Pending::new(now);
                    let command = row.apply(&self.chat, &pending.id)?;
                    pending.change = Some(row);
                    self.reset("");
                    self.pending = Some(pending);
                    return Some(command);
                }
                Action::Refresh => return Some(self.read(now)),
                _ => return None,
            }
        }
        match action {
            Action::Review(index) => {
                let Data::Bridge(bridge) = self.data.as_ref()? else {
                    return None;
                };
                if bridge.rows.get(index)?.editable() {
                    self.review = Some((index, self.bridge_until?));
                    self.serial = self.serial.wrapping_add(1);
                }
                return None;
            }
            Action::Cancel | Action::Confirm => return None,
            Action::Show(page) => {
                if let Query::History { peer, .. } = &page {
                    let listed = match self.data.as_ref()? {
                        Data::Directory(entries) => entries.iter().any(|e| e.peer == *peer),
                        Data::Messages(entries) => {
                            matches!(self.page, Query::Inbox { .. })
                                && entries.iter().any(|e| e.peer == *peer)
                        }
                        Data::Bridge(_) => false,
                    };
                    if !listed || *peer == format!("chat:{}", self.chat) {
                        return None;
                    }
                    self.back.push(self.page.clone());
                } else {
                    self.back.clear();
                }
                self.page = page;
            }
            Action::Back => self.page = self.back.pop()?,
            Action::Next => {
                let next = self.next.take()?;
                self.back.push(std::mem::replace(&mut self.page, next));
            }
            Action::Refresh => (),
        }
        Some(self.read(now))
    }

    fn matches(&self, message: &Value) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| message["request_id"] == p.id)
    }

    pub fn failed(&mut self, message: &Value) -> bool {
        if !self.matches(message) {
            return false;
        }
        self.reset(self.pending.as_ref().unwrap().error());
        true
    }

    pub fn receive(&mut self, deck: &Deck, message: &Value, now: Instant) -> Option<Value> {
        self.tick(deck, now);
        if !self.active(deck) {
            return None;
        }
        if message["type"] == "peer:changed" {
            if message["chat_id"] == self.chat
                && message["peer_id"] == format!("chat:{}", self.chat)
                && !matches!(self.page, Query::Bridge)
            {
                self.changed = true;
            }
            return None;
        }
        if !self.matches(message) {
            return None;
        }
        let pending = self.pending.take()?;
        let operation = if pending.change.is_some() {
            "grok:delivery"
        } else {
            self.page.operation()
        };
        let valid = message["type"] == "peers:result"
            && message["operation"] == operation
            && message["chat_id"] == self.chat
            && message.get("session_id").is_none_or(|id| id == &self.chat);
        if !valid || message["ok"] != true {
            let refused = valid
                && message["ok"] == false
                && message["error"]["commit_state"] == "not_committed";
            self.reset(if refused && pending.change.is_some() {
                "The preference wasn’t changed. Refresh the connection and review it again."
            } else {
                pending.error()
            });
            return None;
        }
        if let Some(row) = pending.change {
            if !row.confirms(&self.chat, &message["result"]) {
                self.reset(UNKNOWN);
                return None;
            }
            let refresh = self.read(now);
            self.notice = "Inbox delivery saved.";
            return Some(refresh);
        }
        let Some((data, next)) = Data::read(&self.chat, &self.page, &message["result"]) else {
            self.reset(INVALID);
            return None;
        };
        if let Data::Bridge(bridge) = &data
            && bridge.rows.iter().any(Connection::editable)
        {
            self.bridge_until = Some(now + REVIEW);
        }
        self.data = Some(data);
        self.next = next;
        None
    }
}

#[cfg(test)]
pub(crate) mod tests;

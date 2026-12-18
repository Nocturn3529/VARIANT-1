use super::{Deck, Value, json, nonce};
use crate::peers::{Data, Query};
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
mod tabs;

#[cfg(test)]
mod tests;

const MAX: usize = 8;
const WAIT: Duration = Duration::from_secs(12);
const UNAVAILABLE: &str =
    "Couldn’t verify this directory page. Search again to read the current list.";

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Reference {
    wire: Value,
    pub label: String,
    pub detail: String,
}

impl Reference {
    fn peer(owner: &str, id: &str, name: &str) -> Option<Self> {
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        if name.is_empty()
            || name.contains('�')
            || id.contains('�')
            || id.strip_prefix("chat:") == Some(owner)
        {
            return None;
        }
        Some(Self {
            wire: json!({"kind":"peer_mention","peer_id":id,"owner_chat_id":owner,"display_name":name}),
            label: format!("@{name}"),
            detail: id.into(),
        })
    }

    fn same(&self, other: &Self) -> bool {
        self.wire["kind"] == other.wire["kind"]
            && self.wire["peer_id"] == other.wire["peer_id"]
            && self.wire["tab_id"] == other.wire["tab_id"]
    }

    fn caption(&self) -> String {
        if self.wire["kind"] == "embedded_tab" {
            return self.label.clone();
        }
        format!("{} ({})", self.label, self.detail)
    }
}

#[derive(Default)]
pub(crate) struct Draft {
    items: Vec<Reference>,
    epoch: u64,
    stale: bool,
}

impl Draft {
    pub fn items(&self) -> &[Reference] {
        &self.items
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    pub fn stale(&self) -> bool {
        self.stale
    }
    pub fn invalidate(&mut self) {
        self.stale = !self.is_empty();
    }
    pub fn remove(&mut self, index: usize) {
        if index < self.items.len() {
            self.items.remove(index);
        }
        if self.is_empty() {
            *self = Self::default();
        }
    }
    pub fn contains(&self, reference: &Reference) -> bool {
        self.items.iter().any(|item| item.same(reference))
    }
    pub(super) fn prepare(
        &self,
        cmd: &mut Value,
        epoch: u64,
        enabled: bool,
    ) -> Result<Option<String>, &'static str> {
        if self.is_empty() {
            return Ok(None);
        }
        if !enabled
            || self.stale
            || self.epoch != epoch
            || self
                .items
                .iter()
                .any(|row| row.wire["owner_chat_id"] != cmd["session_id"])
        {
            return Err("Remove the old mentions and choose them again.");
        }
        let mut display = cmd["text"].as_str().unwrap_or_default().to_owned();
        if display.split_whitespace().next().is_some_and(|c| {
            c.eq_ignore_ascii_case("/remember") || c.eq_ignore_ascii_case("/system-status")
        }) {
            return Err("Remove mentions before sending a local command.");
        }
        if !display.is_empty() {
            display.push_str("\n\n");
        }
        display.push_str(
            &self
                .items
                .iter()
                .map(Reference::caption)
                .collect::<Vec<_>>()
                .join(" "),
        );
        cmd["references"] = Value::Array(self.items.iter().map(|r| r.wire.clone()).collect());
        Ok(Some(display))
    }
}

impl Deck {
    pub fn can_mention(&self) -> bool {
        self.mention_owner
            && self.recovery.native
            && self.can_attach()
            && self.current().is_some_and(|chat| {
                chat.draft_mentions
                    && !chat.mentions.stale
                    && chat.mentions.items.len() < MAX
                    && (chat.mentions.is_empty() || chat.mentions.epoch == self.epoch)
            })
    }

    pub fn add_mention(&mut self, reference: Reference, epoch: u64) -> bool {
        if epoch != self.epoch
            || !self.can_mention()
            || reference.wire["owner_chat_id"] != self.active
        {
            return false;
        }
        let Some(chat) = self.chats.get_mut(&self.active) else {
            return false;
        };
        if chat.mentions.contains(&reference) {
            return false;
        }
        chat.mentions.epoch = epoch;
        chat.mentions.items.push(reference);
        true
    }
}

pub(crate) struct Directory {
    owner: String,
    pub epoch: u64,
    pub search: String,
    query: Query,
    next: Option<Query>,
    pending: Option<(String, Instant)>,
    pub rows: Vec<Reference>,
    pub notice: &'static str,
}

impl Directory {
    pub fn open(deck: &Deck, now: Instant) -> Option<(Self, Value)> {
        if !deck.can_mention() {
            return None;
        }
        let mut panel = Self {
            owner: deck.active.clone(),
            epoch: deck.epoch,
            search: String::new(),
            query: Query::directory(""),
            next: None,
            pending: None,
            rows: vec![],
            notice: "",
        };
        let cmd = panel.read(Query::directory(""), now);
        Some((panel, cmd))
    }

    pub fn current(&self, deck: &Deck) -> bool {
        self.epoch == deck.epoch && self.owner == deck.active && deck.can_mention()
    }

    fn clear(&mut self, notice: &'static str) {
        self.rows.clear();
        self.pending = None;
        self.next = None;
        self.notice = notice;
    }

    fn read(&mut self, query: Query, now: Instant) -> Value {
        self.clear("");
        self.query = query;
        let key = nonce();
        let cmd = self.query.command(&self.owner, &key);
        self.pending = Some((key, now));
        cmd
    }

    pub fn loading(&self) -> bool {
        self.pending.is_some()
    }

    pub fn has_more(&self) -> bool {
        self.next.is_some()
    }

    pub fn search_changed(&mut self) {
        self.clear("Select Search to read matching peers.");
    }

    pub fn request(&mut self, next: bool, now: Instant) -> Option<Value> {
        if self.loading() {
            return None;
        }
        let query = if next {
            self.next.take()?
        } else {
            Query::directory(&self.search)
        };
        Some(self.read(query, now))
    }

    pub fn tick(&mut self, now: Instant) {
        if self
            .pending
            .as_ref()
            .is_some_and(|(_, start)| now.saturating_duration_since(*start) >= WAIT)
        {
            self.clear(UNAVAILABLE);
        }
    }

    pub fn failed(&mut self, value: &Value) {
        if self
            .pending
            .as_ref()
            .is_some_and(|(id, _)| value["request_id"] == *id)
        {
            self.clear(UNAVAILABLE);
        }
    }

    pub fn receive(&mut self, deck: &Deck, value: &Value, now: Instant) {
        self.tick(now);
        if !self.current(deck) {
            self.clear(UNAVAILABLE);
            return;
        }
        if value["type"] == "peer:changed" && value["chat_id"] == self.owner {
            self.clear("The directory changed. Select Search to read it again.");
            return;
        }
        if self
            .pending
            .as_ref()
            .is_none_or(|(id, _)| value["request_id"] != *id)
        {
            return;
        }
        self.clear(UNAVAILABLE);
        if value["type"] != "peers:result"
            || value["operation"] != "list"
            || value["chat_id"] != self.owner
            || value.get("session_id").is_some_and(|id| id != &self.owner)
            || value["ok"] != true
            || !value["error"].is_null()
        {
            return;
        }
        let result = &value["result"];
        let Some((Data::Directory(rows), next)) = Data::read(&self.owner, &self.query, result)
        else {
            return;
        };
        self.rows = rows
            .into_iter()
            .enumerate()
            .filter(|(index, row)| {
                !row.archived && result["items"][*index]["chat_id"] != self.owner
            })
            .filter_map(|(_, row)| Reference::peer(&self.owner, &row.peer, &row.name))
            .collect();
        self.next = next;
        self.notice = if self.rows.is_empty() {
            "No eligible peers on this page."
        } else {
            ""
        };
    }
}

use super::{Deck, Line, nonce};
use crate::local_models::hex;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

mod matches;
pub(crate) use matches::MatchWindow;

const SCHEMA: &str = "variant1.history-page.v1";
const LIMIT: usize = 4 * 1024 * 1024;
const TTL: Duration = Duration::from_secs(15);
const CHANGED: &str = "History changed";
const UNAVAILABLE: &str = "Earlier messages unavailable";

#[derive(Default)]
pub(crate) struct History {
    pages: Option<Box<State>>,
    inspection: Option<Box<matches::Inspection>>,
}
struct State {
    owner: String,
    epoch: u64,
    page: Option<Page>,
    flight: Option<Flight>,
    issue: &'static str,
}
struct Flight {
    request: Option<String>,
    deadline: Instant,
}
struct Page {
    start: u64,
    end: u64,
    total: u64,
    before: Option<Zeroizing<String>>,
    lines: Option<Vec<Line>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Earlier,
    Latest,
    Reload,
    ViewMatch,
    CloseMatch,
}

pub(crate) struct Header {
    pub label: String,
    pub earlier: bool,
    pub viewing: bool,
    pub stale: bool,
    pub waiting: bool,
    pub offer_match: bool,
    pub inspecting: bool,
}

fn rows_ok(rows: &[Value]) -> bool {
    let mut ids = HashSet::new();
    rows.iter().all(|row| {
        let Some(id) = row["node_id"].as_str().filter(|s| !s.is_empty()) else {
            return false;
        };
        if !ids.insert(id)
            || !matches!(row["role"].as_str(), Some("user" | "assistant"))
            || !row["ts"].is_number()
            || !row["text"].is_string()
        {
            return false;
        }
        match row.get("content_omitted") {
            None | Some(Value::Bool(false)) => true,
            Some(Value::Bool(true)) => {
                row["text"] == "Message too large for this view."
                    && row.as_object().is_some_and(|o| o.len() == 5)
            }
            _ => false,
        }
    })
}

impl Page {
    fn parse(
        meta: &Value,
        messages: &Value,
        previous: Option<&Self>,
        route: &Value,
    ) -> Option<Self> {
        let rows = messages.as_array()?;
        let start = meta["start"].as_u64()?;
        let end = meta["end"].as_u64()?;
        let total = meta["total"].as_u64()?;
        let limit = if previous.is_some() { 100 } else { 1000 };
        if meta["schema"] != SCHEMA
            || end > total
            || start > end
            || end - start != rows.len() as u64
            || (total > 0 && rows.is_empty())
            || meta["has_before"] != (start > 0)
            || rows.len() > limit
        {
            return None;
        }
        let before = match (start, meta.get("before")?) {
            (0, Value::Null) => None,
            (1.., Value::String(id)) if hex(id, 48) => Some(Zeroizing::new(id.clone())),
            _ => return None,
        };
        if let Some(newer) = previous {
            if end != newer.start || total != newer.total || before == newer.before {
                return None;
            }
        } else if end != total {
            return None;
        }
        if !rows_ok(rows) || serde_json::to_vec(messages).ok()?.len() > LIMIT {
            return None;
        }
        let lines = previous.map(|_| rows.iter().map(|row| Line::history(row, route)).collect());
        Some(Self {
            start,
            end,
            total,
            before,
            lines,
        })
    }
}

impl State {
    fn invalidate(&mut self, issue: &'static str) {
        self.flight = None;
        self.page = None;
        self.issue = issue;
    }
    fn waiting_for(&self, msg: &Value) -> bool {
        self.flight
            .as_ref()
            .and_then(|f| f.request.as_ref())
            .is_some_and(|id| msg["request_id"] == *id)
    }
    fn poll(&mut self, now: Instant) {
        if self.flight.as_ref().is_some_and(|f| now >= f.deadline) {
            self.invalidate("History request timed out");
        }
    }
}

impl History {
    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }
    pub(super) fn invalidate(&mut self) {
        self.inspection = None;
        if let Some(state) = &mut self.pages {
            state.invalidate(CHANGED);
        }
    }
    pub(super) fn bind(&mut self, epoch: u64, owner: &str, meta: &Value, rows: &Value) {
        self.clear();
        if epoch == 0 || owner.is_empty() || meta["schema"] != SCHEMA {
            return;
        }
        let page = Page::parse(meta, rows, None, &Value::Null);
        if page.as_ref().is_some_and(|p| p.before.is_none()) {
            return;
        }
        self.pages = Some(Box::new(State {
            epoch,
            owner: owner.to_owned(),
            page,
            flight: None,
            issue: UNAVAILABLE,
        }));
    }
    pub(super) fn failed(&mut self, cmd: &Value) -> bool {
        if cmd["type"] == "chat:history:around" {
            return self
                .inspection
                .as_mut()
                .is_some_and(|view| view.failed(cmd));
        }
        let Some(state) = self.pages.as_mut() else {
            return false;
        };
        let matches = match cmd["type"].as_str() {
            Some("chat:history:before") => {
                cmd["session_id"] == state.owner && state.waiting_for(cmd)
            }
            Some("chat:session:get") => {
                cmd["id"] == state.owner
                    && state.flight.as_ref().is_some_and(|f| f.request.is_none())
            }
            _ => false,
        };
        if matches {
            state.invalidate(UNAVAILABLE)
        }
        matches
    }
}

impl Deck {
    fn history_owner(&self) -> bool {
        self.recovery.native
            && self.epoch > 0
            && self.switching.is_none()
            && self
                .history
                .pages
                .as_ref()
                .is_some_and(|p| p.owner == self.active && p.epoch == self.epoch)
            && self
                .current()
                .is_some_and(|c| c.loaded && !c.history_unavailable && c.pending.is_none())
    }
    #[cfg(target_os = "macos")]
    pub(crate) fn speech_lines(&self) -> Option<(&[Line], Option<u64>)> {
        if !self.speech_reply
            || !self.speech_sample
            || !self.ready()
            || self.history.inspection.is_some()
            || self.active.is_empty()
        {
            return None;
        }
        let chat = self.current()?;
        if chat.pending.is_some() || chat.history_unavailable {
            return None;
        }
        if let Some(state) = &self.history.pages {
            if !self.history_owner() || state.flight.is_some() {
                return None;
            }
            let page = state.page.as_ref()?;
            if let Some(lines) = &page.lines {
                return Some((lines, Some(page.start)));
            }
        }
        Some((&chat.lines, None))
    }

    #[cfg(any(test, feature = "smoke"))]
    pub(crate) fn history_total(&self) -> Option<u64> {
        if !self.history_owner() {
            return None;
        }
        Some(self.history.pages.as_ref()?.page.as_ref()?.total)
    }

    pub(crate) fn earlier_lines(&self) -> Option<(&[Line], u64)> {
        if !self.history_owner() {
            return None;
        }
        let page = self.history.pages.as_ref()?.page.as_ref()?;
        Some((page.lines.as_deref()?, page.start))
    }
    pub(crate) fn history_header(&mut self, now: Instant) -> Option<Header> {
        if let Some(header) = self.match_header(now) {
            return Some(header);
        }
        let offer_match = self.can_inspect();
        if !self.history_owner() {
            return offer_match.then(|| Header {
                label: "Search result".into(),
                earlier: false,
                viewing: false,
                stale: false,
                waiting: false,
                offer_match: true,
                inspecting: false,
            });
        }
        let s = self.history.pages.as_mut()?;
        s.poll(now);
        let page = s.page.as_ref();
        let label = if let Some(flight) = &s.flight {
            if flight.request.is_some() {
                "Loading earlier messages…"
            } else {
                "Refreshing history…"
            }
            .into()
        } else if let Some(page) = page {
            format!("{}–{} of {}", page.start + 1, page.end, page.total)
        } else {
            s.issue.into()
        };
        Some(Header {
            label,
            earlier: page.is_some_and(|p| p.before.is_some()),
            viewing: page.is_some_and(|p| p.lines.is_some()),
            stale: page.is_none(),
            waiting: s.flight.is_some(),
            offer_match,
            inspecting: false,
        })
    }

    pub(crate) fn history_action(&mut self, action: Action, now: Instant) -> Option<Value> {
        if action == Action::CloseMatch {
            self.notebook.clear_match();
            self.history.inspection = None;
            return None;
        }
        if !self.ready() || self.history.inspection.is_some() {
            return None;
        }
        if action == Action::ViewMatch {
            return self.inspect_match(now);
        }
        if !self.history_owner() {
            return None;
        }
        let state = self.history.pages.as_mut()?;
        state.poll(now);
        if state.flight.is_some() {
            return None;
        }
        let deadline = now + TTL;
        match action {
            Action::ViewMatch | Action::CloseMatch => None,
            Action::Earlier => {
                let proof = state.page.as_ref()?.before.as_ref()?;
                let id = nonce();
                let command = json!({"type":"chat:history:before","request_id":id,
                    "session_id":state.owner,"before":proof.as_str()});
                state.flight = Some(Flight {
                    request: Some(id),
                    deadline,
                });
                Some(command)
            }
            Action::Latest | Action::Reload => {
                if action == Action::Latest && state.page.as_ref()?.lines.is_none() {
                    return None;
                }
                if action == Action::Reload && state.page.is_some() {
                    return None;
                }
                state.page = None;
                state.flight = Some(Flight {
                    request: None,
                    deadline,
                });
                Some(json!({"type":"chat:session:get","id":state.owner}))
            }
        }
    }

    pub(super) fn history_event(&mut self, msg: &Value, kind: &str, owner: &str) -> bool {
        if owner == self.active {
            match kind {
                "chat:appended" | "start" => self.history.invalidate(),
                "chat:session:error" => self.history.clear(),
                _ => (),
            }
        }
        if matches!(kind, "chat:history:window" | "error")
            && (self.match_event(msg, Instant::now()) || kind == "chat:history:window")
        {
            return true;
        }
        let page = kind == "chat:history:page";
        if !self.history_owner() || (!page && kind != "error") {
            return page;
        }
        let Some(state) = self.history.pages.as_mut() else {
            return page;
        };
        if !state.waiting_for(msg) {
            return page;
        }
        if !page {
            if owner.is_empty() || owner == state.owner {
                state.invalidate(UNAVAILABLE);
                return true;
            }
            return false;
        }
        if owner != state.owner {
            return true;
        }
        state.poll(Instant::now());
        let Some(current) = state.page.as_ref() else {
            return true;
        };
        if current
            .before
            .as_ref()
            .is_none_or(|k| msg["before"] != k.as_str())
        {
            state.invalidate(CHANGED);
            return true;
        }
        let Some(chat) = self.chats.get(owner) else {
            return true;
        };
        if msg["ok"] != true || msg.get("error").is_some() {
            state.invalidate(if msg["error"] == "history_stale" {
                CHANGED
            } else {
                UNAVAILABLE
            });
        } else if let Some(previous) = Page::parse(
            &msg["history_page"],
            &msg["messages"],
            Some(current),
            &chat.route,
        ) {
            state.page = Some(previous);
            state.flight = None;
        } else {
            state.invalidate(UNAVAILABLE);
        }
        true
    }
}

#[cfg(test)]
mod match_tests;
#[cfg(test)]
mod tests;

use super::{Deck, Header, TTL, nonce};
use crate::library::SearchMatch;
use serde_json::{Value, json};
use std::{collections::HashSet, time::Instant};

pub(crate) struct MatchWindow {
    pub request: String,
    pub focus: usize,
    pub before: bool,
    pub after: bool,
    pub rows: Vec<Excerpt>,
}

pub(crate) struct Excerpt {
    pub user: bool,
    pub text: String,
    pub offset: u64,
    pub total: u64,
}

pub(super) struct Inspection {
    owner: String,
    epoch: u64,
    target: SearchMatch,
    request: String,
    state: State,
}

enum State {
    Loading(Instant),
    Loaded(MatchWindow),
    Unavailable,
}

impl Inspection {
    pub(super) fn failed(&mut self, packet: &Value) -> bool {
        if packet["request_id"] != self.request || !matches!(self.state, State::Loading(_)) {
            return false;
        }
        self.state = State::Unavailable;
        true
    }

    fn parse(&self, msg: &Value) -> Option<MatchWindow> {
        if msg["type"] != "chat:history:window"
            || msg["session_id"] != self.owner
            || msg.get("chat_id").is_some_and(|v| v != &self.owner)
            || msg["node_id"] != self.target.node
            || msg["branch_id"] != self.target.branch
            || msg.get("error").is_some()
            || msg.get("ok").is_some_and(|v| v != true)
        {
            return None;
        }
        let before = msg["has_before"].as_bool()?;
        let after = msg["has_after"].as_bool()?;
        let messages = msg["messages"]
            .as_array()
            .filter(|m| (1..=5).contains(&m.len()))?;
        let mut rows = Vec::new();
        let mut focus = None;
        let mut seen = HashSet::new();
        for message in messages {
            let node = message["node_id"].as_str()?;
            let user = match message["role"].as_str()? {
                "user" => true,
                "assistant" => false,
                _ => return None,
            };
            let timestamp = message["ts"].as_f64()?;
            let offset = message["text_offset"].as_u64()?;
            let total = message["text_total_chars"].as_u64()?;
            let text = message["text"].as_str()?;
            let count = text.chars().take(4097).count() as u64;
            if node.is_empty()
                || node.trim() != node
                || node.chars().take(513).count() > 512
                || !seen.insert(node)
                || count > 4096
                || offset.checked_add(count)? > total
                || (count == 0 && total > 0)
            {
                return None;
            }
            if node == self.target.node {
                if user != self.target.user || timestamp != self.target.timestamp {
                    return None;
                }
                focus = Some(rows.len());
            }
            rows.push(Excerpt {
                user,
                text: text.into(),
                offset,
                total,
            });
        }
        let focus = focus?;
        let following = rows.len() - focus - 1;
        if focus > 2 || following > 2 || (before && focus != 2) || (after && following != 2) {
            return None;
        }
        Some(MatchWindow {
            request: self.request.clone(),
            rows,
            focus,
            before,
            after,
        })
    }
}

impl Deck {
    fn target(&self) -> Option<(&SearchMatch, &str)> {
        if !self.recovery.native
            || self.epoch == 0
            || self.switching.is_some()
            || !self
                .current()
                .is_some_and(|c| c.loaded && !c.history_unavailable && c.pending.is_none())
        {
            return None;
        }
        self.notebook
            .message_match(&self.active)
            .or_else(|| self.library.message_match(&self.active))
    }

    pub(super) fn can_inspect(&self) -> bool {
        self.target().is_some()
            && self.history.inspection.is_none()
            && self
                .history
                .pages
                .as_ref()
                .is_none_or(|s| s.flight.is_none())
    }

    pub(super) fn inspect_match(&mut self, now: Instant) -> Option<Value> {
        if !self.can_inspect() {
            return None;
        }
        let (target, query) = self.target()?;
        let request = nonce();
        let command = json!({"type":"chat:history:around","request_id":request,
            "session_id":self.active,"query":query,"node_id":target.node,"expected_branch_id":target.branch});
        self.history.inspection = Some(Box::new(Inspection {
            owner: self.active.clone(),
            epoch: self.epoch,
            target: target.clone(),
            request,
            state: State::Loading(now + TTL),
        }));
        Some(command)
    }

    fn inspecting(&self) -> Option<&Inspection> {
        let state = self.history.inspection.as_deref()?;
        (state.epoch == self.epoch
            && state.owner == self.active
            && self.target()?.0 == &state.target)
            .then_some(state)
    }

    pub(crate) fn match_window(&self) -> Option<&MatchWindow> {
        match &self.inspecting()?.state {
            State::Loaded(window) => Some(window),
            _ => None,
        }
    }

    pub(super) fn match_event(&mut self, msg: &Value, now: Instant) -> bool {
        if self.inspecting().is_none() {
            self.history.inspection = None;
            return false;
        }
        let Some(state) = self.history.inspection.as_mut() else {
            return false;
        };
        let State::Loading(until) = state.state else {
            return false;
        };
        if msg["request_id"] != state.request {
            return false;
        }
        state.state = if now < until
            && let Some(window) = state.parse(msg)
        {
            State::Loaded(window)
        } else {
            State::Unavailable
        };
        true
    }

    pub(super) fn match_header(&mut self, now: Instant) -> Option<Header> {
        if self.inspecting().is_none() {
            self.history.inspection = None;
            return None;
        }
        let state = self.history.inspection.as_mut()?;
        if matches!(state.state, State::Loading(until) if now >= until) {
            state.state = State::Unavailable;
        }
        let label = match state.state {
            State::Loading(_) => "Loading search match…",
            State::Loaded(_) => "Search match · Read only",
            State::Unavailable => "Match unavailable. Search again.",
        };
        Some(Header {
            label: label.into(),
            earlier: false,
            viewing: false,
            stale: false,
            waiting: matches!(state.state, State::Loading(_)),
            offer_match: false,
            inspecting: true,
        })
    }
}

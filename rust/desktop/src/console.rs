mod input;
mod output;
mod records;
mod resize;
pub(crate) mod screen;
pub(crate) mod search;
mod share;
mod split;

use crate::deck::Deck;
pub(crate) use input::Direct;
use output::{FRAMES, Output, PAGE};
pub use records::{Entry, Key, Kind, Mode};
pub use resize::Dimensions;
use resize::Resize;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

const UNKNOWN: &str = "The terminal action wasn’t confirmed. Refresh to check before trying again.";
const INVALID: &str = "Couldn’t verify these sessions. Refresh to check again.";
const IDLE: Duration = Duration::from_secs(3);
const INTERVAL: Duration = Duration::from_millis(180);

#[derive(Clone)]
enum Call {
    Scan,
    Read(Key),
    Open { beside: bool },
    Send(Key),
    Input(Key),
    Resize(Key, Dimensions),
    Interrupt(Key),
    Stop(Key),
}

impl Call {
    fn owner(&self) -> Option<&Key> {
        match self {
            Self::Read(k)
            | Self::Send(k)
            | Self::Input(k)
            | Self::Interrupt(k)
            | Self::Stop(k)
            | Self::Resize(k, _) => Some(k),
            _ => None,
        }
    }

    fn method(&self) -> (&'static str, &'static str) {
        match self {
            Self::Scan => ("execution", "get"),
            Self::Read(k) => (k.kind.name(), k.kind.read()),
            Self::Open { .. } => ("terminal", "open"),
            Self::Send(_) | Self::Input(_) => ("terminal", "write"),
            Self::Resize(..) => ("terminal", "resize"),
            Self::Interrupt(k) => (k.kind.name(), "signal"),
            Self::Stop(k) => (
                k.kind.name(),
                if k.kind == Kind::Terminal {
                    "close"
                } else {
                    "stop"
                },
            ),
        }
    }

    fn effect(&self) -> bool {
        !matches!(self, Self::Read(_) | Self::Scan)
    }
}

struct Request {
    id: String,
    call: Call,
    until: Instant,
}

struct Review {
    target: Key,
    revision: u64,
    pid: Option<u64>,
    until: Instant,
    resize: Option<Resize>,
    paste: Option<input::Paste>,
    draft: Option<share::Draft>,
}

#[derive(Default)]
pub struct Console {
    pub open: bool,
    owner: String,
    epoch: u64,
    pub rows: Vec<Entry>,
    pub output: Output,
    pub(crate) watch: Option<split::Watch>,
    pub(crate) picking_split: bool,
    pub line: Zeroizing<String>,
    selection: Option<Key>,
    request: Option<Request>,
    ready: bool,
    guarded: bool,
    guarded_resize: bool,
    guarded_input: bool,
    pub(crate) direct: Direct,
    halted: bool,
    scan: Option<Instant>,
    poll: Option<Instant>,
    review: Option<Review>,
    pub note: &'static str,
}

impl Console {
    pub fn selected(&self) -> Option<&Entry> {
        self.selection
            .as_ref()
            .and_then(|key| self.rows.iter().find(|r| r.key == *key))
    }

    pub fn active(&self, deck: &Deck) -> bool {
        self.open
            && !self.owner.is_empty()
            && self.owner == deck.active
            && self.epoch == deck.epoch
            && deck.ready()
    }

    pub fn ready(&self) -> bool {
        self.ready && !self.halted
    }
    pub fn controls(&self) -> bool {
        self.ready() && self.guarded
    }
    pub fn writing(&self) -> bool {
        self.request.as_ref().is_some_and(|req| req.call.effect())
    }
    pub fn confirming(&self) -> bool {
        self.review.is_some()
    }
    pub fn cancel(&mut self) {
        self.review = None;
    }

    fn switch(&mut self, key: Option<Key>) {
        if self.selection == key {
            return;
        }
        self.review = None;
        self.line.zeroize();
        self.direct.reset();
        self.picking_split = false;
        self.selection = key;
        self.output = Output::tail(self.selected().map_or(0, |entry| entry.end));
        self.sync_screen();
        self.poll = None;
    }

    pub fn select(&mut self, key: &Key) {
        if !self.ready() || self.writing() || !self.rows.iter().any(|r| r.key == *key) {
            return;
        }
        if self.watch.as_ref().is_some_and(|w| w.key == *key) {
            self.swap_watch();
            return;
        }
        self.request = None;
        self.switch(Some(key.clone()));
        self.note = "";
    }

    fn clear(&mut self, deck: &mut Deck) {
        if self.writing()
            && let Some(chat) = deck.chats.get_mut(&self.owner)
        {
            chat.notice = UNKNOWN.into();
        }
        *self = Self {
            open: self.open,
            ..Self::default()
        };
    }

    fn uncertain(&mut self, effect: bool) {
        self.direct.reset();
        self.halted = true;
        self.end_watch();
        self.review = None;
        self.request = None;
        self.note = if effect { UNKNOWN } else { INVALID };
    }

    pub fn refresh(&mut self) {
        if !self.writing() {
            self.direct.reset();
            self.request = None;
            self.halted = false;
            self.ready = false;
            self.review = None;
            self.scan = None;
            self.note = "";
        }
    }

    fn command(&mut self, call: Call, now: Instant) -> Option<Value> {
        if call.effect() && !self.controls() {
            return None;
        }
        let id = Uuid::new_v4().to_string();
        let (family, operation) = call.method();
        let mut msg =
            json!({"type":format!("{family}:{operation}"),"chat_id":self.owner,"request_id":id});
        if let Some(key) = call.owner() {
            msg[key.kind.id_field()] = key.id.clone().into();
            if call.effect() {
                let row = self.selected().filter(|r| r.key == *key && r.running())?;
                msg["expected_pid"] = row.pid?.into();
                msg["expected_revision"] = row.revision.into();
            }
        }
        match &call {
            Call::Scan => msg["limit"] = json!(1),
            Call::Read(key) => {
                msg["after_cursor"] = self.read_cursor(key)?.into();
                msg["max_bytes"] = PAGE.into();
                msg["max_frames"] = FRAMES.into();
            }
            Call::Open { .. } => {
                msg["cols"] = 100.into();
                msg["rows"] = 28.into();
                if self.guarded_input {
                    msg["environment"] = json!({"TERM":"xterm-256color"});
                }
            }
            Call::Send(_) => {
                let end = if self.selected().is_some_and(|e| e.mode == Mode::Pty) {
                    '\r'
                } else {
                    '\n'
                };
                let mut line = std::mem::take(&mut *self.line);
                line.push(end);
                msg["data"] = line.into();
            }
            Call::Input(_) => {}
            Call::Interrupt(_) => msg["name"] = "interrupt".into(),
            Call::Resize(_, size) => {
                let current = self.dimensions()?;
                if !size.valid() || current == *size {
                    return None;
                }
                msg["cols"] = size.cols.into();
                msg["rows"] = size.rows.into();
                msg["approved"] = true.into();
            }
            Call::Stop(_) => msg["force"] = true.into(),
        }
        if call.effect() && !matches!(call, Call::Input(_)) {
            self.direct.reset();
        }
        self.request = Some(Request {
            id,
            call,
            until: now + Duration::from_secs(12),
        });
        Some(msg)
    }

    pub fn update(&mut self, deck: &mut Deck, visible: bool, now: Instant) -> Option<Value> {
        if !visible || !self.active(deck) {
            if !self.owner.is_empty() {
                self.clear(deck);
            }
            if !visible || !self.open || !deck.ready() || deck.active.is_empty() {
                return None;
            }
            self.owner = deck.active.clone();
            self.epoch = deck.epoch;
        }
        if self.review.as_ref().is_some_and(|r| now >= r.until) {
            self.review = None;
        }
        if self.request.as_ref().is_some_and(|r| now >= r.until) {
            self.uncertain(self.writing());
        }
        if self.halted || self.request.is_some() || self.direct.pending() {
            return None;
        }
        if self.scan.is_none_or(|next| now >= next) {
            return self.command(Call::Scan, now);
        }
        let key = self.next_read(now)?;
        self.command(Call::Read(key), now)
    }

    pub fn start(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        if !self.active(deck) || !self.ready() || self.writing() || self.confirming() {
            return None;
        }
        self.note = "";
        self.command(Call::Open { beside: false }, now)
    }

    pub fn can_send(&self) -> bool {
        self.controls()
            && self.output.search.is_none()
            && !self.picking_split
            && !self.writing()
            && !self.confirming()
            && self
                .selected()
                .is_some_and(|r| r.running() && r.key.kind == Kind::Terminal)
            && !self.line.is_empty()
            && self.line.len() <= 16384
            && !self.line.chars().any(|c| {
                c.is_control() || matches!(c,'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
            })
    }

    pub fn submit(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        if !self.active(deck) || !self.can_send() {
            return None;
        }
        self.note = "";
        self.command(Call::Send(self.selection.clone()?), now)
    }

    pub fn interrupt(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        if !self.active(deck)
            || !self.ready()
            || self.writing()
            || self.confirming()
            || !self.selected()?.running()
        {
            return None;
        }
        self.note = "";
        self.command(Call::Interrupt(self.selection.clone()?), now)
    }

    pub fn review_stop(&mut self, now: Instant) {
        self.begin_review(None, now);
    }

    fn begin_review(&mut self, resize: Option<Resize>, now: Instant) {
        if !self.controls() || self.writing() || self.confirming() {
            return;
        }
        if let Some(row) = self.selected().filter(|e| e.running()) {
            self.review = Some(Review {
                target: row.key.clone(),
                pid: row.pid,
                revision: row.revision,
                until: now + Duration::from_secs(30),
                resize,
                paste: None,
                draft: None,
            });
            self.direct.reset();
        }
    }

    fn matches_review(&self, review: &Review, now: Instant) -> bool {
        now < review.until
            && self.selected().is_some_and(|row| {
                row.key == review.target
                    && if review.draft.is_some() {
                        row.key.kind == Kind::Terminal && row.chat_owned
                    } else {
                        row.running()
                    }
                    && row.pid == review.pid
                    && row.revision == review.revision
                    && review
                        .resize
                        .is_none_or(|r| self.dimensions() == Some(r.before))
            })
    }

    pub fn stop(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        let review = self.review.take()?;
        if review.resize.is_some()
            || review.paste.is_some()
            || review.draft.is_some()
            || !self.active(deck)
            || !self.ready()
            || self.writing()
            || !self.matches_review(&review, now)
        {
            return None;
        }
        self.note = "";
        self.command(Call::Stop(review.target), now)
    }

    pub fn failed(&mut self, msg: &Value) -> bool {
        if !self
            .request
            .as_ref()
            .is_some_and(|r| msg["request_id"] == r.id)
        {
            return false;
        }
        self.uncertain(self.writing());
        true
    }

    fn accept(&mut self, call: &Call, msg: &Value, now: Instant) -> Option<()> {
        if msg["chat_id"] != self.owner {
            return None;
        }
        let (family, op) = call.method();
        if matches!(call, Call::Scan) {
            let rows = records::inventory(&self.owner, msg)?;
            if let Some(prev) = self.selected()
                && let Some(current) = rows.iter().find(|e| e.key == prev.key)
            {
                if current.revision < prev.revision || current.end < prev.end {
                    return None;
                }
                if current.pid != prev.pid
                    || current.mode != prev.mode
                    || current.chat_owned != prev.chat_owned
                {
                    self.review = None;
                    self.line.zeroize();
                    self.output = Output::tail(current.end);
                    self.poll = None;
                    self.direct.reset();
                } else if current.revision != prev.revision || !current.running() {
                    self.direct.reset();
                }
            }
            self.guarded = msg["guarded_controls"] == true;
            self.guarded_resize = self.guarded && msg["guarded_resize"] == true;
            self.guarded_input = self.guarded && msg["guarded_input"] == true;
            if !self.guarded {
                self.line.zeroize();
                if self.draft_review().is_none() {
                    self.review = None;
                }
            }
            self.reconcile_watch(&rows)?;
            self.rows = rows;
            if self.selected().is_none() {
                self.switch(self.rows.first().map(|r| r.key.clone()));
            }
            if self.selected().is_some_and(|r| r.end < self.output.cursor) {
                return None;
            }
            self.scan = Some(now + IDLE);
            self.ready = true;
        } else {
            if msg["schema"] != "variant1.execution-command.v1" || msg["operation"] != op {
                return None;
            }
            if msg["type"] == format!("{family}:rejected") {
                if matches!(call, Call::Resize(..) | Call::Input(_)) && !resize::declined(msg) {
                    return None;
                }
                self.note = "The host declined this action. Refresh to check the session.";
                self.halted = true;
                self.review = None;
                self.direct.reset();
                return Some(());
            }
            let result = &msg["result"];
            if msg["type"] != format!("{family}:accepted") || result["chat_id"] != self.owner {
                return None;
            }
            if let Call::Read(k) = call {
                self.read_page(k, result, now)?;
            } else {
                let kind = call.owner().map_or(Kind::Terminal, |key| key.kind);
                let row = Entry::parse(&self.owner, kind, result)?;
                if let Call::Resize(_, size) = call
                    && (row.size != Some(*size)
                        || !row.running()
                        || msg.get("outcome_unconfirmed").is_some_and(|v| v != false))
                {
                    return None;
                }
                if call.owner().is_some_and(|k| *k != row.key) {
                    return None;
                }
                let key = row.key.clone();
                if let Some(previous) = self.rows.iter_mut().find(|e| e.key == key) {
                    if matches!(call, Call::Input(_))
                        && (previous.revision.checked_add(1) != Some(row.revision)
                            || !row.running()
                            || row.mode != Mode::Pty
                            || !row.chat_owned
                            || row.pid != previous.pid
                            || row.viewport != previous.viewport
                            || msg.get("outcome_unconfirmed").is_some_and(|v| v != false))
                    {
                        return None;
                    }
                    if matches!(call, Call::Open { .. })
                        || row.revision <= previous.revision
                        || (matches!(call, Call::Send(_) | Call::Interrupt(_) | Call::Resize(..))
                            && row.pid != previous.pid)
                        || row.end < previous.end
                    {
                        return None;
                    }
                    *previous = row;
                } else if matches!(call, Call::Open { .. }) {
                    self.rows.insert(0, row);
                } else {
                    return None;
                }
                if matches!(call, Call::Open { beside: true }) {
                    self.watch(&key);
                } else {
                    self.switch(Some(key));
                }
                self.poll = None;
                self.scan = Some(now + IDLE);
            }
        }
        self.sync_screen();
        self.sync_watch();
        if !self.can_type() {
            if self.direct.focused || self.direct.pending() {
                self.direct.reset();
            }
            if self.paste().is_some() {
                self.review = None;
            }
        }
        if self
            .review
            .as_ref()
            .is_some_and(|r| !self.matches_review(r, now))
        {
            self.review = None;
        }
        Some(())
    }

    fn sync_screen(&mut self) {
        let size = self
            .selected()
            .filter(|r| r.mode == Mode::Pty)
            .and_then(|r| r.viewport);
        match (size, &mut self.output.screen) {
            (Some(dim), Some(screen)) => screen.resize(dim),
            (Some(dim), None) => {
                if self.output.cursor > 0 {
                    self.output = Output::tail(self.selected().map_or(0, |entry| entry.end));
                    self.poll = None;
                }
                self.output.screen = Some(screen::Screen::new(dim));
            }
            (None, _) => self.output.screen = None,
        }
    }

    pub fn receive(&mut self, deck: &Deck, msg: &Value, now: Instant) -> bool {
        if !self.active(deck)
            || !self
                .request
                .as_ref()
                .is_some_and(|r| msg["request_id"] == r.id)
        {
            return false;
        }
        let req = self.request.take().unwrap();
        if now >= req.until || self.accept(&req.call, msg, now).is_none() {
            self.uncertain(req.call.effect());
        }
        true
    }
}

#[cfg(test)]
#[path = "console/tests.rs"]
mod tests;

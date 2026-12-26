mod compose;
mod controller;
mod data;
mod launch;
mod lookups;
mod permission;
mod sessions;
mod setup;
use crate::deck::Deck;
pub use compose::{Composer, Kind, LIMIT, Stage};
pub use controller::Controller;
pub use data::{Connection, Data};
pub use launch::Launch;
pub use lookups::Lookups;
pub use permission::Permission;
use serde_json::{Value, json};
pub use sessions::{Sessions, Source};
pub use setup::Setup;
use std::time::{Duration, Instant};
use uuid::Uuid;

const PAGE: usize = 20;
const INVALID: &str = "Couldn’t verify this page. Refresh to try again.";
const UNKNOWN: &str =
    "The delivery change wasn’t confirmed. Refresh to check the saved preference.";
const REVIEW: Duration = Duration::from_secs(30);

pub fn clear_private_fields(message: &mut Value) {
    use zeroize::Zeroize;
    let Some(result) = message.get_mut("result") else {
        return;
    };
    for path in [
        "/review_id",
        "/cursor",
        "/review/review_id",
        "/controller_id",
        "/permission_id",
    ] {
        if let Some(Value::String(token)) = result.pointer_mut(path) {
            token.zeroize();
        }
    }
    for field in ["items", "pending_permissions"] {
        if let Some(rows) = result.get_mut(field).and_then(Value::as_array_mut) {
            for row in rows {
                for key in ["review_id", "controller_id", "permission_id", "tool_call"] {
                    if let Some(Value::String(token)) = row.get_mut(key) {
                        token.zeroize();
                    }
                }
            }
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum Query {
    Inbox { before: u64 },
    Sent { before: u64 },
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
            Self::Inbox { .. } | Self::Sent { .. } => "inbox",
            Self::Directory { .. } => "list",
            Self::History { .. } => "history",
            Self::Bridge => "grok:status",
        }
    }

    pub(crate) fn command(&self, owner: &str, id: &str) -> Value {
        let mut msg = match self {
            Self::Inbox { before } => {
                json!({"direction":"incoming","newest":true,"limit":PAGE,"before":before})
            }
            Self::Sent { before } => {
                json!({"direction":"outgoing","newest":true,"limit":PAGE,"before":before})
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
    Compose(usize),
    ReplyTo(usize),
    ReviewMessage,
    EditMessage,
    SendMessage,
    InspectReceipt,
    ReopenLookup(String),
    ForgetLookup,
    Show(Query),
    Refresh,
    Back,
    Next,
    Review(usize),
    ReviewSetup,
    ConfirmSetup,
    ReviewSessions,
    ListSessions,
    CloseSessions,
    ReviewLaunch(Option<usize>),
    ConfirmLaunch,
    ReviewController(usize),
    Connect,
    Disconnect,
    ReviewPermission(usize),
    ChoosePermission(usize),
    ConfirmPermission,
    Cancel,
    Confirm,
}

enum Request {
    Read(Instant),
    Delivery(Connection),
    ReviewSetup {
        profile: String,
        started: Instant,
    },
    ApplySetup(String),
    ReviewSessions(Instant),
    ListSessions,
    ReviewLaunch {
        target: Box<launch::Target>,
        started: Instant,
    },
    ApplyLaunch {
        profile: String,
        session: String,
    },
    ReviewController {
        target: controller::Target,
        started: Instant,
    },
    ApplyController {
        target: controller::Target,
        connected: bool,
    },
    AnswerPermission(Box<permission::Receipt>),
}

struct Pending {
    id: String,
    until: Instant,
    request: Request,
}

impl Pending {
    fn new(now: Instant) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            until: now + Duration::from_secs(15),
            request: Request::Read(now),
        }
    }

    fn error(&self) -> &'static str {
        match self.request {
            Request::Read(_) => INVALID,
            Request::Delivery(_) => UNKNOWN,
            Request::ReviewSetup { .. } => setup::INVALID,
            Request::ApplySetup(_) => setup::UNCERTAIN,
            Request::ReviewSessions(_) => sessions::INVALID,
            Request::ListSessions => sessions::UNCONFIRMED,
            Request::ReviewLaunch { .. } => launch::INVALID,
            Request::ApplyLaunch { .. } => launch::UNCERTAIN,
            Request::ReviewController { .. } => controller::INVALID,
            Request::ApplyController { .. } => controller::UNCERTAIN,
            Request::AnswerPermission(_) => permission::UNCERTAIN,
        }
    }
}

pub struct Panel {
    epoch: u64,
    chat: String,
    pending: Option<Pending>,
    review: Option<(usize, Instant)>,
    bridge_until: Option<Instant>,
    source_controls: bool,
    pub messaging: bool,
    pub composer: Option<Composer>,
    pub lookups: Lookups,
    setup: Option<Setup>,
    pub sessions: Option<Box<Sessions>>,
    pub launch: Option<Box<Launch>>,
    pub controller: Option<Box<Controller>>,
    permission: Option<Box<Permission>>,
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
    pub fn open(deck: &Deck, now: Instant, trial: bool) -> Option<(Box<Self>, Value)> {
        if !deck.ready() || deck.active.is_empty() {
            return None;
        }
        let mut panel = Box::new(Self {
            epoch: deck.epoch,
            chat: deck.active.clone(),
            pending: None,
            review: None,
            bridge_until: None,
            source_controls: !cfg!(feature = "bundled") && !trial,
            messaging: !trial,
            composer: None,
            lookups: Lookups::default(),
            setup: None,
            sessions: None,
            launch: None,
            controller: None,
            permission: None,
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

    fn source_bridge(&self) -> Option<&data::Bridge> {
        let Data::Bridge(bridge) = self.data.as_ref()? else {
            return None;
        };
        (self.source_controls && self.page == Query::Bridge && bridge.published).then_some(bridge)
    }

    pub fn waiting(&self) -> bool {
        self.pending.is_some() || self.composer.as_ref().is_some_and(Composer::waiting)
    }

    pub fn saving(&self) -> bool {
        self.composer.as_ref().is_some_and(Composer::sending)
            || self.pending.as_ref().is_some_and(|p| {
                matches!(
                    p.request,
                    Request::Delivery(_)
                        | Request::ApplySetup(_)
                        | Request::ApplyLaunch { .. }
                        | Request::ApplyController { .. }
                        | Request::AnswerPermission(_)
                )
            })
    }

    pub fn waiting_label(&self) -> &'static str {
        match self.pending.as_ref().map(|p| &p.request) {
            Some(Request::ApplySetup(_)) => "Applying Grok setup…",
            Some(Request::ReviewSetup { .. }) => "Checking Grok setup…",
            Some(Request::ReviewSessions(_)) => "Checking the Grok session source…",
            Some(Request::ListSessions) => "Reading saved Grok sessions…",
            Some(Request::ReviewLaunch { .. }) => "Checking Grok and the working directory…",
            Some(Request::ApplyLaunch { .. }) => "Starting Grok in Terminal…",
            Some(Request::ReviewController { .. }) => "Checking the live Grok session…",
            Some(Request::AnswerPermission(_)) => "Sending the one-time decision to Grok…",
            Some(Request::ApplyController {
                connected: true, ..
            }) => "Connecting this chat to Grok…",
            Some(Request::ApplyController {
                connected: false, ..
            }) => "Disconnecting this chat from Grok…",
            _ if self.saving() => "Saving delivery preference…",
            _ => "Loading…",
        }
    }

    fn reset(&mut self, notice: &'static str) {
        self.composer = None;
        self.pending = None;
        self.review = None;
        self.setup = None;
        self.sessions = None;
        self.launch = None;
        self.controller = None;
        self.permission = None;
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
        } else if let Some(draft) = &mut self.composer {
            draft.tick(now);
        } else if let Some(p) = &self.pending
            && now >= p.until
        {
            self.reset(p.error());
        } else if self
            .sessions
            .as_ref()
            .and_then(|s| s.review.as_ref())
            .is_some_and(|r| now >= r.until)
        {
            self.reset("Session review expired. Refresh to check Grok again.");
        } else if self.setup.as_ref().is_some_and(|r| now >= r.until) {
            self.reset("Setup review expired. Refresh to check Grok again.");
        } else if self
            .launch
            .as_deref()
            .and_then(Launch::deadline)
            .is_some_and(|until| now >= until)
        {
            self.reset("Launch review expired. Refresh the bridge to start again.");
        } else if self
            .controller
            .as_ref()
            .is_some_and(|state| now >= state.until)
        {
            self.reset("Connection review expired. Refresh the bridge to review it again.");
        } else if self.permission.as_ref().is_some_and(|p| now >= p.until) {
            self.reset("Grok permission expired. Refresh to check for pending requests.");
        } else if self.bridge_until.is_some_and(|end| now >= end) {
            self.reset("The connection details expired. Refresh to check the bridge again.");
        }
    }

    pub fn act(&mut self, deck: &Deck, action: Action, now: Instant) -> Option<Value> {
        self.tick(deck, now);
        if !self.active(deck) || self.waiting() {
            return None;
        }
        if self.composer.is_some() {
            return self.message_action(action, now);
        }
        if self.sessions.is_some() {
            return self.session_action(action, now);
        }
        if self.launch.is_some() {
            return self.launch_action(action, now);
        }
        if self.controller.is_some() {
            return self.controller_action(action, now);
        }
        if self.permission_review().is_some() {
            return self.permission_action(action, now);
        }
        if self.setup.is_some() {
            return match action {
                Action::Cancel => {
                    self.reset("Setup cancelled. Refresh to check Grok again.");
                    None
                }
                Action::Refresh => Some(self.read(now)),
                Action::ConfirmSetup => self.confirm_setup(now),
                _ => None,
            };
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
                    pending.request = Request::Delivery(row);
                    self.reset("");
                    self.pending = Some(pending);
                    return Some(command);
                }
                Action::Refresh => return Some(self.read(now)),
                _ => return None,
            }
        }
        match action {
            Action::ReopenLookup(id) => {
                self.reopen_lookup(&id);
                return None;
            }
            Action::ForgetLookup => return None,
            Action::Compose(_) | Action::ReplyTo(_) => {
                self.start_message(action);
                return None;
            }
            Action::ReviewMessage
            | Action::EditMessage
            | Action::SendMessage
            | Action::InspectReceipt => return None,
            Action::Review(index) => {
                let Data::Bridge(bridge) = self.data.as_ref()? else {
                    return None;
                };
                if bridge.rows.get(index)?.editable() {
                    self.review = Some((index, self.bridge_until?));
                    self.permission = None;
                    self.serial = self.serial.wrapping_add(1);
                }
                return None;
            }
            Action::ReviewSetup => return self.request_setup(now),
            Action::ReviewSessions => return self.start_sessions(now),
            Action::ReviewLaunch(None) => return self.review_launch(None, now),
            Action::ReviewLaunch(Some(_)) | Action::ConfirmLaunch => return None,
            Action::ReviewController(index) => return self.review_controller(index, now),
            Action::ReviewPermission(index) => return self.review_permission(index),
            Action::ChoosePermission(_) | Action::ConfirmPermission => return None,
            Action::Connect | Action::Disconnect => return None,
            Action::ListSessions | Action::CloseSessions => return None,
            Action::Cancel | Action::Confirm | Action::ConfirmSetup => return None,
            Action::Show(page) => {
                if let Query::History { peer, .. } = &page {
                    let listed = match self.data.as_ref()? {
                        Data::Directory(entries) => entries.iter().any(|e| e.peer == *peer),
                        Data::Messages(entries) => {
                            matches!(self.page, Query::Inbox { .. } | Query::Sent { .. })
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
        if let Some(draft) = &mut self.composer {
            return draft.failed(message);
        }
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
        if let Some(draft) = &mut self.composer {
            if draft.receive(&self.chat, message, &self.lookups) {
                self.changed = true;
            }
            return None;
        }
        if !self.matches(message) {
            return None;
        }
        let pending = self.pending.take()?;
        let operation = match pending.request {
            Request::Read(_) => self.page.operation(),
            Request::Delivery(_) => "grok:delivery",
            Request::ReviewSetup { .. } | Request::ApplySetup(_) => "grok:setup",
            Request::ReviewSessions(_) | Request::ListSessions => "grok:sessions",
            Request::ReviewLaunch { .. } | Request::ApplyLaunch { .. } => "grok:launch",
            Request::ReviewController { .. } | Request::ApplyController { .. } => "grok:connect",
            Request::AnswerPermission(_) => "grok:permission",
        };
        let valid = message["type"] == "peers:result"
            && message["operation"] == operation
            && message["chat_id"] == self.chat
            && message.get("session_id").is_none_or(|id| id == &self.chat);
        let strict = matches!(
            operation,
            "grok:launch" | "grok:connect" | "grok:permission"
        );
        if !valid || message["ok"] != true || (strict && !message["error"].is_null()) {
            let refused = valid
                && message["ok"] == false
                && (!strict || message["result"].is_null())
                && message["error"]["commit_state"] == "not_committed";
            self.reset(match pending.request {
                Request::Delivery(_) if refused => {
                    "The preference wasn’t changed. Refresh the connection and review it again."
                }
                Request::ApplySetup(_) if refused => {
                    "Grok setup wasn’t changed. Refresh before reviewing it again."
                }
                Request::ListSessions if refused => {
                    "The Grok helper didn’t start. Refresh the bridge and review the source again."
                }
                Request::ApplyLaunch { .. } if refused => {
                    "Grok didn’t start. Check the adapter and working directory before a new review."
                }
                Request::ApplyController { .. } if refused => {
                    "Grok declined this connection change. Refresh to check the current status."
                }
                Request::AnswerPermission(_) if refused => {
                    "Grok didn’t accept the decision. Refresh the bridge to check the request."
                }
                _ => pending.error(),
            });
            return None;
        }
        if let Request::AnswerPermission(receipt) = pending.request {
            self.permission_response(&receipt, &message["result"]);
            return None;
        }
        if matches!(
            pending.request,
            Request::ReviewController { .. } | Request::ApplyController { .. }
        ) {
            self.controller_response(pending.request, &message["result"]);
            return None;
        }
        if matches!(
            pending.request,
            Request::ReviewLaunch { .. } | Request::ApplyLaunch { .. }
        ) {
            self.launch_response(pending.request, &message["result"]);
            return None;
        }
        if matches!(
            pending.request,
            Request::ReviewSessions(_) | Request::ListSessions
        ) {
            self.session_response(pending.request, &message["result"]);
            return None;
        }
        if matches!(
            pending.request,
            Request::ReviewSetup { .. } | Request::ApplySetup(_)
        ) {
            return self.setup_response(pending.request, &message["result"], now);
        }
        if let Request::Delivery(row) = pending.request {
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
            && bridge
                .rows
                .iter()
                .any(|row| row.editable() || (self.source_controls && row.control.is_some()))
        {
            self.bridge_until = Some(now + REVIEW);
        }
        self.data = Some(data);
        self.next = next;
        if let Request::Read(started) = pending.request
            && let Some(bridge) = self.source_bridge()
        {
            self.permission = Permission::read(bridge, &message["result"], started, now);
        }
        None
    }
}

#[cfg(test)]
pub(crate) mod tests;

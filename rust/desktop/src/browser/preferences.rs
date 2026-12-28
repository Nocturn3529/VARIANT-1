pub(crate) mod options;
pub(crate) mod trace;
mod video;
use crate::deck::Deck;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use trace::Trace;
use uuid::Uuid;

const UNKNOWN: &str = "Couldn’t confirm the browser choice. Refresh to check.";
const LOST: &str = "Couldn’t confirm the browser action. Check this chat before trying again.";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    Chat,
    Default,
}

impl Scope {
    fn name(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Default => "default",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Selection {
    pub label: &'static str,
    pub embedded: bool,
    pub managed: bool,
    revision: i64,
}

impl Selection {
    fn read(value: &Value) -> Option<Self> {
        let mode = value["selection"]["mode"].as_str()?;
        Some(Self {
            label: match mode {
                "embedded" => "Built-in browser",
                "personal" => "Personal profile copy",
                "managed" => "Managed browser",
                "cloud" => "Cloud browser",
                "cdp" => "Existing browser (CDP)",
                _ => return None,
            },
            embedded: mode == "embedded",
            managed: mode == "managed",
            revision: value["revision"].as_i64().filter(|n| *n >= 0)?,
        })
    }
}

#[derive(Clone, PartialEq, Eq)]
enum Target {
    BuiltIn,
    Managed,
    Trace,
    Configured(Value, String),
}

impl Target {
    fn selection(&self) -> Value {
        match self {
            Self::Configured(selection, _) => selection.clone(),
            Self::BuiltIn => json!({"mode":"embedded"}),
            Self::Managed | Self::Trace => {
                json!({"mode":"managed","headed":false,"record_sessions":false})
            }
        }
    }

    fn matches(&self, msg: &Value) -> bool {
        let selection = &msg["selection"];
        match self {
            Self::Configured(chosen, _) => {
                msg["approved_for_process"] == true
                    && options::public(chosen) == *selection
                    && (msg["type"] == "browser:state"
                        || msg["reviewed_sha256"] == options::digest(chosen))
            }
            Self::BuiltIn => selection["mode"] == "embedded",
            Self::Managed | Self::Trace => *selection == self.selection(),
        }
    }
}

pub struct Status {
    pub selection: Selection,
    pub inherited: bool,
    pub summary: &'static str,
    pub requires_choice: bool,
    help: Option<&'static str>,
}
impl Status {
    fn read(msg: &Value) -> Option<Self> {
        let selection = Selection::read(msg)?;
        let state = msg["state"].as_str()?;
        let summary = match state {
            "idle" if selection.embedded => "No tabs open",
            "idle" => "Approved for this launch · Not started",
            "connecting" if !selection.embedded => "Connecting…",
            "login_required" if !selection.embedded => "Sign-in required",
            "ready" => "Connected",
            "connection_failed" if !selection.embedded => "Couldn’t connect",
            "connection_failed" if selection.embedded => "Couldn’t check open tabs",
            "selection_required" if operation(msg).is_some() => "Waiting for you",
            "selection_required" if !selection.embedded => "Approval required for this chat",
            _ => return None,
        };
        Some(Self {
            selection,
            summary,
            help: match state {
                "connecting" => Some("Connecting to the selected browser…"),
                "login_required" => Some("Browser sign-in required."),
                "connection_failed" => Some("Browser connection failed."),
                "selection_required" => Some("Review this chat’s browser choice."),
                _ => None,
            },
            requires_choice: state == "selection_required",
            inherited: match msg["selection_source"].as_str()? {
                "default" => true,
                "chat" => false,
                _ => return None,
            },
        })
    }
}

fn operation(msg: &Value) -> Option<&str> {
    msg["pending_operation_id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control))
}

#[derive(PartialEq, Eq, Debug, Clone, Copy)]
pub enum Action {
    Choose,
    Retry,
    Cancel,
    Refresh,
}

fn allowed(msg: &Value, selection: Selection) -> Option<Action> {
    let actions = msg["actions"].as_array()?;
    if msg["state"] != "selection_required" || !actions.iter().any(|a| a == "cancel") {
        return None;
    }
    let select = actions.iter().any(|a| a == "select_profile");
    let retry = actions.iter().any(|a| a == "retry");
    match (select, retry) {
        (true, false) if !selection.embedded => Some(Action::Choose),
        (false, true) => Some(Action::Retry),
        _ => None,
    }
}

struct Choice {
    run: String,
    admission: String,
    id: String,
    until: Instant,
    action: Action,
    selected: Option<(Target, i64)>,
}

enum Query {
    State,
    Settings,
    Recordings,
    Save(Scope, i64, Target),
    Resolve(String, Action),
}

struct Request {
    id: String,
    kind: Query,
    deadline: Instant,
}

#[derive(Default)]
pub struct Preferences {
    pub(crate) options: Option<Box<options::Editor>>,
    chat: String,
    epoch: u64,
    request: Option<Request>,
    waiting: Option<Choice>,
    previous: Option<String>,
    pub current: Option<Status>,
    pub default: Option<Selection>,
    pub recordings: Option<Vec<video::Recording>>,
    pub(crate) review_video: Option<usize>,
    pub error: &'static str,
    pub notice: Option<&'static str>,
    pub confirm_default: bool,
    pub managed_available: bool,
    pub confirm_managed: bool,
    pub(crate) trace: Option<Box<Trace>>,
    pub(crate) allow_next_trace: bool,
    trace_capability: bool,
    managed_turn: Option<(String, String)>,
    dismissed: Option<&'static str>,
}

impl Preferences {
    fn request(&mut self, kind: Query, now: Instant) -> Value {
        let id = Uuid::new_v4().to_string();
        let mut cmd = match &kind {
            Query::State => json!({"type":"browser:state:get","chat_id":self.chat}),
            Query::Settings => {
                let mut cmd = json!({"type":"browser:settings:get"});
                if !self.chat.is_empty() {
                    cmd["profile_chat_id"] = json!(self.chat);
                }
                cmd
            }
            Query::Recordings => json!({"type":"browser:recordings:get","chat_id":self.chat}),
            Query::Save(scope, revision, target) => {
                let mut cmd = json!({"type":"browser:selection:set","scope":scope.name(),
                    "expected_revision":revision,"selection":target.selection()});
                if *target == Target::Trace && *scope == Scope::Chat {
                    cmd["allow_next_trace"] = json!(true);
                }
                if let Target::Configured(_, scope) = target {
                    cmd["review_scope"] = json!(scope);
                    if let Some(wait) = &self.waiting {
                        cmd["operation_id"] = json!(wait.id);
                    }
                }
                if *target != Target::BuiltIn {
                    cmd["confirmed"] = json!(true);
                }
                if *scope == Scope::Chat {
                    cmd["chat_id"] = json!(self.chat)
                }
                cmd
            }
            Query::Resolve(operation, action) => {
                json!({"type":"browser:resolve","chat_id":self.chat,
                 "operation_id":operation,"action":if *action == Action::Retry { "retry" } else { "cancel" }})
            }
        };
        cmd["request_id"] = json!(id);
        self.review_video = None;
        if matches!(kind, Query::Settings) {
            self.options = None;
        } else if let Some(editor) = &mut self.options {
            editor.close();
        }
        self.request = Some(Request {
            id,
            kind,
            deadline: now + Duration::from_secs(12),
        });
        self.error = "";
        self.confirm_default = false;
        self.confirm_managed = false;
        self.allow_next_trace = false;
        cmd
    }

    pub fn busy(&self) -> bool {
        self.request.is_some()
    }

    pub fn prompt(&self) -> Option<Action> {
        self.waiting.as_ref().map(|w| w.action)
    }

    pub(crate) fn help(
        &mut self,
        deck: &Deck,
        slow_action: bool,
        now: Instant,
    ) -> Option<&'static str> {
        if self.epoch != deck.epoch
            || self.chat != deck.active
            || self.chat.is_empty()
            || !deck.ready()
            || self.waiting.is_some()
            || self.trace.is_some()
        {
            return None;
        }
        let pending = deck
            .current()?
            .pending
            .as_ref()
            .is_some_and(|turn| !turn.stopping);
        let resuming = self.managed_turn.as_ref().is_some_and(|(run, admission)| {
            deck.current()
                .is_some_and(|c| c.active_turn(run, admission))
        });
        let message =
            if !self.error.is_empty() {
                Some("Browser status unavailable.")
            } else if self.request.as_ref().is_some_and(|q| {
                q.deadline.saturating_duration_since(now) <= Duration::from_secs(9)
            }) {
                Some("Waiting for the browser…")
            } else if let Some(help) = self.current.as_ref().and_then(|s| s.help) {
                Some(help)
            } else if slow_action {
                Some("Waiting for the built-in browser…")
            } else if pending
                && (resuming
                    || self
                        .current
                        .as_ref()
                        .is_some_and(|s| s.selection.managed && !s.requires_choice))
            {
                Some("Managed browser for this chat")
            } else {
                None
            };
        if self.dismissed == message {
            return None;
        }
        self.dismissed = None;
        message
    }

    pub(crate) fn dismiss_help(&mut self, message: &'static str) {
        self.dismissed = Some(message);
    }

    pub(crate) fn check_status(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        if self.chat != deck.active || self.epoch != deck.epoch || self.chat.is_empty() {
            return None;
        }
        self.sync(deck, now);
        if !deck.ready() || self.busy() || self.waiting.is_some() || self.trace.is_some() {
            return None;
        }
        self.dismissed = None;
        Some(self.request(Query::State, now))
    }

    fn reset_chat(&mut self, deck: &Deck) {
        *self = Self {
            chat: deck.active.clone(),
            epoch: deck.epoch,
            ..Default::default()
        }
    }

    pub fn sync(&mut self, deck: &Deck, now: Instant) {
        if deck.epoch == 0
            || self.chat != deck.active
            || self.epoch != deck.epoch
            || deck.switching.is_some()
        {
            self.reset_chat(deck);
            return;
        }
        self.sync_trace(deck, now);
        if self.allow_next_trace && (!self.confirm_managed || !self.can_arm(deck)) {
            self.cancel_managed();
        }
        if let Some(wait) = &self.waiting {
            if !deck.sessions.iter().any(|s| s.id == self.chat)
                || !deck
                    .current()
                    .is_some_and(|c| c.loaded && c.active_turn(&wait.run, &wait.admission))
            {
                self.waiting = None;
                self.confirm_managed = false;
                self.current = None;
                if !matches!(
                    self.request.as_ref().map(|r| &r.kind),
                    Some(Query::Resolve(..))
                ) {
                    self.request = None;
                }
            } else if now >= wait.until {
                self.waiting = None;
                self.confirm_managed = false;
                self.request = None;
                self.current = None;
                self.notice = Some("The browser request expired.");
            }
        }
        if self.request.as_ref().is_some_and(|r| now >= r.deadline) {
            self.failure(UNKNOWN);
        }
    }

    pub fn refresh(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        self.sync(deck, now);
        if !deck.ready() || self.busy() || self.waiting.is_some() {
            return None;
        }
        self.current = None;
        self.default = None;
        self.recordings = None;
        self.managed_available = false;
        self.trace_capability = false;
        Some(self.request(Query::Settings, now))
    }

    pub fn recordings(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        self.sync(deck, now);
        if !deck.ready() || self.busy() || self.waiting.is_some() {
            return None;
        }
        self.recordings = None;
        Some(self.request(Query::Recordings, now))
    }

    pub fn select(&mut self, deck: &Deck, scope: Scope, now: Instant) -> Option<Value> {
        self.sync(deck, now);
        if !deck.ready()
            || self.busy()
            || self.waiting.is_some()
            || deck.current()?.pending.is_some()
            || self.trace.is_some()
        {
            return None;
        }
        let selection = match scope {
            Scope::Chat => self.current.as_ref()?.selection,
            Scope::Default if self.confirm_default => self.default?,
            Scope::Default => return None,
        };
        if selection.embedded {
            return None;
        }
        Some(self.request(Query::Save(scope, selection.revision, Target::BuiltIn), now))
    }

    pub fn can_manage(&self, deck: &Deck) -> bool {
        self.managed_available
            && self.trace.is_none()
            && deck.ready()
            && !self.busy()
            && self.chat == deck.active
            && self.epoch == deck.epoch
            && self
                .current
                .as_ref()
                .is_some_and(|s| !s.selection.managed || s.requires_choice)
            && match self.prompt() {
                Some(Action::Choose) => true,
                None => deck.current().is_some_and(|c| c.pending.is_none()),
                _ => false,
            }
    }

    pub(crate) fn can_arm(&self, deck: &Deck) -> bool {
        self.trace_capability
            && self.managed_available
            && self.trace.is_none()
            && self.waiting.is_none()
            && !self.busy()
            && self.chat == deck.active
            && self.epoch == deck.epoch
            && deck.ready()
            && self.current.is_some()
            && deck
                .current()
                .is_some_and(|c| c.pending.is_none() && c.controls_idle())
            && deck.recovery.status().is_none()
            && !deck.questions.pending(&deck.active)
    }

    pub(crate) fn reselecting(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|s| s.selection.managed && !s.requires_choice)
    }

    pub(crate) fn cancel_managed(&mut self) {
        self.review_video = None;
        if let Some(options) = self.options.as_mut().filter(|o| o.open) {
            options.close();
        }
        self.confirm_managed = false;
        self.allow_next_trace = false;
    }

    pub fn allow_managed(&mut self, deck: &Deck, now: Instant) -> Option<Value> {
        let tracing = self.allow_next_trace;
        self.sync(deck, now);
        if !self.confirm_managed || tracing != self.allow_next_trace {
            return None;
        }
        let target = if self.allow_next_trace {
            if !self.can_arm(deck) {
                return None;
            }
            Target::Trace
        } else if self.can_manage(deck) {
            Target::Managed
        } else {
            return None;
        };
        let revision = self.current.as_ref()?.selection.revision;
        Some(self.request(Query::Save(Scope::Chat, revision, target), now))
    }

    pub fn decide(&mut self, deck: &Deck, action: Action, now: Instant) -> Option<Value> {
        self.sync(deck, now);
        if !deck.ready() || self.busy() {
            return None;
        }
        let wait = self.waiting.as_ref()?;
        if action != Action::Cancel && action != wait.action {
            return None;
        }
        Some(match action {
            Action::Choose => self.request(
                Query::Save(
                    Scope::Chat,
                    self.current.as_ref()?.selection.revision,
                    Target::BuiltIn,
                ),
                now,
            ),
            Action::Refresh => self.request(Query::State, now),
            Action::Retry | Action::Cancel => {
                self.request(Query::Resolve(wait.id.clone(), action), now)
            }
        })
    }

    fn matches(&self, msg: &Value) -> bool {
        self.request
            .as_ref()
            .is_some_and(|req| msg["request_id"] == req.id)
    }

    pub fn failed(&mut self, msg: &Value) -> bool {
        if self.trace.as_ref().is_some_and(|trace| trace.matches(msg)) {
            self.trace = None;
            self.notice = Some(trace::UNKNOWN);
            return true;
        }
        if !self.matches(msg) {
            return false;
        }
        self.failure(UNKNOWN);
        true
    }

    fn failure(&mut self, message: &'static str) {
        self.error = message;
        if self
            .request
            .as_ref()
            .is_some_and(|q| matches!(q.kind, Query::Save(_, _, Target::Trace)))
        {
            self.notice = Some(message);
        }
        self.confirm_default = false;
        self.cancel_managed();
        self.options = None;
        self.current = None;
        self.default = None;
        if matches!(
            self.request.take().map(|req| req.kind),
            Some(Query::Resolve(..))
        ) {
            self.waiting = None;
            self.notice = Some(LOST);
        } else if let Some(w) = &mut self.waiting {
            w.action = Action::Refresh;
        }
    }

    fn offer(&mut self, deck: &Deck, msg: &Value, now: Instant) -> Option<()> {
        let id = operation(msg)?;
        let turn = deck.current()?.pending.as_ref()?;
        if self.waiting.is_some()
            || self.previous.as_deref() == Some(id)
            || msg["chat_id"] != self.chat
            || self.chat.is_empty()
            || !deck.sessions.iter().any(|s| s.id == self.chat)
            || deck.switching.is_some()
            || turn.stopping
            || turn.run.is_empty()
            || turn.admission.is_empty()
            || turn.ticket.is_empty()
            || msg["run_id"] != turn.run
            || msg["admission_id"] != turn.admission
            || !deck.current()?.active_turn(&turn.run, &turn.admission)
        {
            return None;
        }
        let status = Status::read(msg)?;
        let action = allowed(msg, status.selection)?;
        if action != Action::Choose {
            return None;
        }
        self.waiting = Some(Choice {
            run: turn.run.clone(),
            admission: turn.admission.clone(),
            id: id.to_owned(),
            until: now + Duration::from_secs(120),
            action,
            selected: None,
        });
        self.previous = Some(id.to_owned());
        self.options = None;
        self.current = Some(status);
        self.request = None;
        self.confirm_default = false;
        self.confirm_managed = false;
        self.error = "";
        Some(())
    }

    pub fn receive(&mut self, deck: &Deck, msg: &Value, now: Instant) -> Option<Value> {
        self.sync(deck, now);
        if deck.epoch == 0 || deck.switching.is_some() {
            return None;
        }
        let kind = msg["type"].as_str()?;
        if kind == "browser:state" && msg.get("request_id").is_none() {
            self.offer(deck, msg, now)?;
            self.managed_available = false;
            if self.current.as_ref()?.selection.managed {
                return Some(self.request(Query::Settings, now));
            }
            return None;
        }
        if !self.matches(msg) {
            return None;
        }
        let request = self.request.as_ref()?;
        let global = matches!(
            request.kind,
            Query::Settings | Query::Save(Scope::Default, _, _)
        );
        if (global && msg["chat_id"].as_str().is_some_and(|id| !id.is_empty()))
            || (!global && msg["chat_id"] != self.chat)
        {
            return None;
        }
        if !msg["error"].is_null() {
            self.failure(match msg["error"]["code"].as_str() {
                Some("revision_conflict") => {
                    "Browser settings changed. Refresh before trying again."
                }
                Some("session_busy") => "Finish the current turn before changing browsers.",
                Some("unsupported_selection") => "Browser options unavailable. Check the selected installation, profile or provider and refresh.",
                Some("browser_owner_required") => "Open this chat in the connected main window and refresh.",
                _ => UNKNOWN,
            });
            return None;
        }
        let mut next = None;
        match (&request.kind, kind) {
            (Query::Settings, "browser:settings")
                if let Some(default) = Selection::read(&msg["default"]) =>
            {
                self.default = Some(default);
                self.options = options::Editor::read(msg, &self.chat);
                if self.waiting.is_some()
                    && self.current.as_ref().is_some_and(|s| !s.selection.managed)
                    && let Some(editor) = self.options.as_mut()
                {
                    editor.reset();
                }
                self.trace_capability = msg["catalog"]["managed_trace_review"] == 1
                    && msg["catalog"]["trace_requires_share"] == true;
                self.managed_available = msg["catalog"]["headless_available"] != false
                    && msg["catalog"]["modes"]
                        .as_array()
                        .is_some_and(|modes| modes.iter().any(|m| m == "managed"));
                if self.waiting.is_none() {
                    next = Some(Query::State);
                }
            }
            (Query::State, "browser:state") if let Some(status) = Status::read(msg) => {
                self.managed_turn = None;
                self.dismissed = None;
                if let Some(w) = &mut self.waiting {
                    if operation(msg) != Some(w.id.as_str())
                        || msg["run_id"] != w.run
                        || msg["admission_id"] != w.admission
                    {
                        self.waiting = None;
                        self.confirm_managed = false;
                        self.notice = Some("The browser request is no longer waiting.");
                    } else if let Some(action) = allowed(msg, status.selection) {
                        w.action = if action == Action::Retry
                            && (status.inherited
                                || !w.selected.as_ref().is_some_and(|(target, revision)| {
                                    status.selection.revision == *revision && target.matches(msg)
                                })) {
                            Action::Cancel
                        } else {
                            action
                        };
                    } else {
                        self.failure(UNKNOWN);
                        return None;
                    }
                }
                self.current = Some(status);
            }
            (Query::Save(scope, revision, target), "browser:selection:result")
                if msg["ok"] == true
                    && msg["scope"] == scope.name()
                    && target.matches(msg)
                    && revision
                        .checked_add(1)
                        .is_some_and(|n| msg["revision"] == n) =>
            {
                if *target == Target::Trace {
                    let Some(grant) = Trace::arm(deck, &msg["trace"], now) else {
                        self.failure("Trace permission could not be confirmed. Check the browser before sending a message.");
                        return None;
                    };
                    self.trace = Some(grant);
                }
                if let Some(wait) = &mut self.waiting {
                    wait.selected = msg["revision"].as_i64().map(|r| (target.clone(), r));
                }
                next = Some(
                    if *scope == Scope::Default
                        || self.waiting.is_none()
                            && self.options.is_some()
                            && *target != Target::Trace
                    {
                        Query::Settings
                    } else {
                        Query::State
                    },
                );
            }
            (Query::Resolve(id, action), "browser:resolve:result")
                if msg["operation_id"] == *id && msg["ok"] == true =>
            {
                self.managed_turn = self
                    .waiting
                    .as_ref()
                    .filter(|w| {
                        *action == Action::Retry && matches!(w.selected, Some((Target::Managed, _)))
                    })
                    .map(|w| (w.run.clone(), w.admission.clone()));
                self.waiting = None;
                self.confirm_managed = false;
                self.current = None;
            }
            (Query::Recordings, "browser:recordings") if let Some(rows) = recordings(msg) => {
                self.recordings = Some(rows)
            }
            _ => {
                self.failure(UNKNOWN);
                return None;
            }
        }
        self.request = None;
        next.map(|kind| self.request(kind, now))
    }
}

fn recordings(msg: &Value) -> Option<Vec<video::Recording>> {
    let items = msg["items"].as_array()?;
    if items.len() > 8192 {
        return None;
    }
    items.iter().map(video::Recording::read).collect()
}

#[cfg(test)]
#[path = "preferences_tests.rs"]
mod tests;

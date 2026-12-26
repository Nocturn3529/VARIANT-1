use super::{Browser, Group, Saved, Storage, Tab, permitted, store};
use crate::deck::Deck;
use eframe::egui::Context;
use serde_json::{Value, json};
use std::{
    collections::{HashSet, VecDeque},
    time::{Duration, Instant},
};
use uuid::Uuid;
use wry::dpi::{LogicalPosition, LogicalSize};

#[path = "document.rs"]
mod document;
#[path = "history.rs"]
mod history;
#[path = "snapshot.rs"]
pub(super) mod snapshot;

pub(super) struct Meta {
    pub id: String,
    pub agent: bool,
    pub internal: bool,
    opened_run: String,
    touched_run: String,
    mark: Option<String>,
    pub shown: bool,
    pub presented: bool,
}

impl Default for Meta {
    fn default() -> Self {
        Self {
            id: format!("url:{}", Uuid::new_v4()),
            agent: false,
            internal: false,
            opened_run: String::new(),
            touched_run: String::new(),
            mark: None,
            shown: false,
            presented: false,
        }
    }
}

impl Meta {
    fn kept(&self) -> Option<&str> {
        self.mark.as_deref().or(self.shown.then_some("shown"))
    }

    pub fn retain(&self) -> bool {
        !self.agent || self.kept().is_some()
    }

    fn temporary(&self) -> bool {
        !self.retain() && !self.touched_run.is_empty()
    }
}

fn field<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

fn failure(code: &str, error: &str) -> Value {
    json!({"ok":false,"code":code,"error":error,"phase":"browser"})
}
fn missing() -> Value {
    failure(
        "TAB_NOT_FOUND",
        "The requested tab is not open in this chat.",
    )
}
fn result(id: &str, receipt: Value) -> Value {
    let mut reply = json!({"type":"browser:host:result","id":id});
    reply["result"] = receipt;
    reply
}

impl Tab {
    fn address_for_host(&self) -> &str {
        if permitted(&self.loaded) {
            &self.loaded
        } else {
            "about:blank"
        }
    }

    fn row(&self, owner: &str, active: bool) -> Value {
        let id = &self.meta.id;
        let url = self.address_for_host();
        let mut target = json!({"id":id,"tab_id":id,"owner_chat_id":owner,
            "active":active,"shown":self.meta.presented && (self.view.is_none() || self.visible),
            "opened_by":if self.meta.agent {"agent"} else {"user"},
            "storage_scope":"chat_until_quit","title":self.title.borrow().as_str(),"url":url,
            "loading":self.loading.get(),"document_epoch":self.document.get(),
            "document_ready":!self.loading.get() && (self.view.is_some() || self.loaded.is_empty())});
        if let Some(kept) = self.meta.kept() {
            target["kept"] = json!(kept);
        }
        if !self.meta.opened_run.is_empty() {
            target["opened_run_id"] = json!(self.meta.opened_run);
        }
        target
    }

    pub(super) fn navigate(
        &mut self,
        url: &str,
        storage: &Storage,
        ctx: &Context,
        frame: &eframe::Frame,
    ) -> Result<(), Value> {
        let blank = url == "about:blank";
        if !blank && (!permitted(url) || url.len() > store::MAX_URL) {
            return Err(failure("INVALID_URL", "Enter an HTTP or HTTPS address."));
        }
        self.popup.close();
        self.downloads.start_navigation();
        let start = if let Some(view) = &self.view {
            self.load(view, url)
        } else if blank {
            Ok(())
        } else {
            let bounds = wry::Rect {
                position: LogicalPosition::new(0., 0.).into(),
                size: LogicalSize::new(900., 640.).into(),
            };
            self.build(frame, ctx, bounds, storage, url)
        };
        start.map_err(|_| failure("GUEST_NOT_READY", "The web page could not start loading."))?;
        self.failure = None;
        self.address = if blank { String::new() } else { url.into() };
        if self.view.is_none() {
            self.loaded.clear();
        }
        self.loading.set(self.view.is_some());
        self.document.set(super::next_document());
        Ok(())
    }
}

#[derive(Default)]
struct PendingPage {
    tab: String,
    movement: Option<history::Movement>,
    navigated: bool,
    show: bool,
}

impl Group {
    fn dispatch(
        &mut self,
        command: &Value,
        requested: &str,
        displayed: bool,
        ctx: &Context,
        frame: &eframe::Frame,
    ) -> Result<PendingPage, Value> {
        let action = field(command, "action");
        if action == "tabs" {
            return Ok(PendingPage::default());
        }
        if document::input(action) || matches!(action, "wait" | "back" | "forward" | "reload") {
            if field(command, "tab_id").is_empty() || requested != command["tab_id"] {
                return Err(document::stale());
            }
            let index = self.resolve(requested).ok_or_else(missing)?;
            let tab = &self.tabs[index];
            document::validate(tab, command)?;
            let movement = if matches!(action, "back" | "forward" | "reload") {
                tab.downloads.start_navigation();
                history::Movement::start(tab, action)?
            } else {
                None
            };
            return Ok(PendingPage {
                tab: requested.into(),
                navigated: movement.is_some(),
                movement,
                ..Default::default()
            });
        }
        let run = field(command, "run_id");
        let internal = command["internal"] == true;
        let mut navigated = false;
        let mut show = false;
        let index = if action == "new_page"
            && (requested.is_empty() || self.resolve(requested).is_none())
        {
            if self.tabs.len() >= store::LIMIT {
                return Err(failure(
                    "TAB_LIMIT",
                    "Close a tab before opening another page.",
                ));
            }
            let mut tab = Tab::default();
            if !requested.is_empty() {
                tab.meta.id = requested.into();
            }
            tab.meta.agent = true;
            tab.meta.internal = internal;
            tab.meta.opened_run = run.into();
            let url = field(command, "url");
            tab.navigate(
                if url.is_empty() { "about:blank" } else { url },
                &self.storage,
                ctx,
                frame,
            )?;
            self.tabs.push(tab);
            show = !internal && displayed;
            self.tabs.len() - 1
        } else {
            if requested.is_empty()
                && matches!(action, "mark_page" | "activate_page" | "screenshot")
            {
                return Err(missing());
            }
            self.resolve(requested).ok_or_else(missing)?
        };
        let tab = &mut self.tabs[index];
        match action {
            "open" | "navigate" => {
                let url = field(command, "url");
                if url.is_empty() {
                    return Err(failure("INVALID_URL", "Navigation needs an address."));
                }
                if command["reload"] == true
                    || url != tab.loaded
                    || tab.view.is_none()
                    || tab.tracker.borrow().failed()
                {
                    let first = tab.address_for_host() == "about:blank"
                        && !tab.meta.shown
                        && url != "about:blank";
                    tab.navigate(url, &self.storage, ctx, frame)?;
                    tab.meta.internal = internal;
                    show = first && !internal && displayed;
                    navigated = true;
                    self.dirty = true;
                }
            }
            "mark_page" => {
                let mark = field(command, "mark");
                if !matches!(mark, "handoff" | "deliverable") {
                    return Err(failure(
                        "INVALID_MARK",
                        "Expected a handoff or deliverable.",
                    ));
                }
                if tab.meta.agent && !run.is_empty() {
                    tab.meta.mark = Some(mark.into());
                    self.dirty = true;
                }
            }
            "activate_page" => show = command["visible"] == true && displayed,
            "new_page" | "read" | "state" | "screenshot" | "drain_downloads" | "downloads" => {}
            _ => {
                return Err(failure(
                    "UNSUPPORTED_BROWSER_COMMAND",
                    "This action is unavailable in the native browser.",
                ));
            }
        }
        if !run.is_empty() && tab.meta.agent {
            tab.meta.touched_run = run.into();
        }
        if show {
            self.current = index;
            self.dirty = true;
            self.focus = false;
            self.error.clear();
        }
        if !matches!(
            action,
            "mark_page" | "drain_downloads" | "downloads" | "screenshot"
        ) {
            self.bound = tab.meta.id.clone();
        }

        Ok(PendingPage {
            tab: tab.meta.id.clone(),
            navigated,
            movement: None,
            show,
        })
    }

    fn rows(&self, owner: &str) -> Vec<Value> {
        self.tabs
            .iter()
            .enumerate()
            .map(|(idx, t)| t.row(owner, idx == self.current))
            .collect()
    }

    fn remove_matching(&mut self, check: impl Fn(&Meta) -> bool) -> Vec<String> {
        let current = self.tabs.get(self.current).map(|t| t.meta.id.clone());
        let mut closed = Vec::new();
        self.tabs.retain(|tab| {
            if check(&tab.meta) {
                closed.push(tab.meta.id.clone());
                false
            } else {
                true
            }
        });
        if !closed.is_empty() {
            self.current = current
                .and_then(|id| self.tabs.iter().position(|t| t.meta.id == id))
                .unwrap_or_else(|| self.current.min(self.tabs.len().saturating_sub(1)));
            if closed.contains(&self.bound) {
                self.bound.clear();
            }
            self.dirty = true;
            self.error.clear();
        }
        closed
    }

    fn resolve(&self, requested: &str) -> Option<usize> {
        let id = if requested.is_empty() {
            &self.bound
        } else {
            requested
        };
        if id.is_empty() {
            return self.tabs.get(self.current).map(|_| self.current);
        }
        self.tabs.iter().position(|tab| tab.meta.id == id)
    }
}

struct Envelope {
    id: String,
    owner: String,
    body: Value,
    received: Instant,
}

impl Envelope {
    // Both hosts send only the action, chat and completed run. A targeted
    // close or a malformed request must never inherit the cleanup exemption.
    fn cleanup_run(&self) -> Option<&str> {
        let run = self.body["run_id"].as_str()?;
        (self.body["action"] == "cleanup_run"
            && self.body.as_object()?.len() == 3
            && self.id.bytes().all(|b| b.is_ascii_graphic())
            && !self.owner.is_empty()
            && self.owner.trim() == self.owner
            && !self.owner.chars().any(char::is_control)
            && (1..=256).contains(&run.len())
            && run.bytes().all(|b| b.is_ascii_graphic()))
        .then_some(run)
    }
}

struct Job {
    envelope: Envelope,
    tab: String,
    page: Option<document::Operation>,
    capture: Option<snapshot::Capture>,
    movement: Option<history::Movement>,
    navigated: bool,
    navigation_serial: Option<u64>,
}

#[derive(Default)]
pub(super) struct Bridge {
    foreground: Option<String>,
    registering: Option<String>,
    registered: bool,
    pub(super) mentions: bool,
    ids: HashSet<String>,
    queue: VecDeque<Envelope>,
    jobs: Vec<Job>,
    replies: Vec<Value>,
}

impl Browser {
    pub(crate) fn slow_action(&self, chat: &str, now: Instant) -> bool {
        self.bridge
            .queue
            .iter()
            .chain(self.bridge.jobs.iter().map(|job| &job.envelope))
            .any(|request| {
                request.owner == chat
                    && !chat.is_empty()
                    && !matches!(
                        field(&request.body, "action"),
                        "tabs" | "state" | "downloads" | "drain_downloads" | "cleanup_run"
                    )
                    && now.saturating_duration_since(request.received)
                        >= Duration::from_millis(2500)
            })
    }

    pub fn registered(&self) -> bool {
        self.bridge.registered
    }

    pub(crate) fn has_work(&self, chat: &str) -> bool {
        self.bridge
            .queue
            .iter()
            .any(|entry| entry.owner == chat && entry.cleanup_run().is_none())
            || self
                .bridge
                .jobs
                .iter()
                .any(|job| job.envelope.owner == chat)
    }

    pub fn register(&mut self, recovery: bool) -> Value {
        self.disconnect();
        let key = Uuid::new_v4().to_string();
        self.bridge.registering = Some(key.clone());
        let mut command = json!({"type":"browser:host:register","request_id":key,
            "page_actions":["back","forward","reload","select","wait"]});
        if recovery {
            command["selection_recovery"] = true.into();
        }
        command
    }

    pub fn registration_unavailable(&mut self, msg: &Value) -> bool {
        if msg["type"] == "error"
            && msg["error"] == "unsupported_operation"
            && self
                .bridge
                .registering
                .as_ref()
                .is_some_and(|id| msg["request_id"] == *id)
        {
            self.bridge.registering = None;
            return true;
        }
        false
    }

    pub fn disconnect(&mut self) {
        self.local_owner = None;
        for tab in self.groups.values_mut().flat_map(|g| &mut g.tabs) {
            tab.retire_tools();
            tab.popup.close();
            tab.downloads.invalidate();
        }
        if self.bridge.registered {
            for tab in self.groups.values().flat_map(|group| &group.tabs) {
                if tab.document.get() != 0 {
                    tab.document.set(super::next_document());
                }
            }
        }
        self.bridge = Bridge::default();
        self.preferences = Default::default();
    }

    pub fn receive(&mut self, msg: &Value) {
        if msg["type"] == "browser:host:registered" {
            self.bridge.mentions = msg["available"] == true
                && self
                    .bridge
                    .registering
                    .as_ref()
                    .is_some_and(|id| msg["request_id"] == *id)
                && msg["error"].is_null()
                && msg.get("embedded").is_none_or(|v| v == true)
                && msg.get("schema").is_none();
            self.bridge.registering = None;
            self.bridge.registered = msg["available"] == true;
            if self.bridge.registered
                && let Some(active) = msg["active_runs"].as_array()
            {
                for (owner, group) in &mut self.groups {
                    group.remove_matching(|meta| {
                        meta.temporary()
                            && !active.iter().any(|row| {
                                row["owner_chat_id"] == *owner && row["run_id"] == meta.touched_run
                            })
                    });
                }
            }
            return;
        }
        let id = field(msg, "id");
        if msg["type"] != "browser:host:command"
            || id.is_empty()
            || id.len() > 256
            || !self.bridge.registered
        {
            return;
        }
        if self.bridge.ids.contains(id) {
            return;
        }
        if self.bridge.queue.len() + self.bridge.jobs.len() >= 64 || self.bridge.ids.len() >= 65536
        {
            self.bridge.replies.push(result(
                id,
                failure("HOST_BUSY", "The browser command queue is full."),
            ));
            return;
        }
        self.bridge.ids.insert(id.into());
        let body = &msg["command"];
        self.bridge.queue.push_back(Envelope {
            id: id.into(),
            owner: field(body, "owner_chat_id").into(),
            body: body.clone(),
            received: Instant::now(),
        });
    }

    pub fn prepare(&mut self, ctx: &Context, frame: &eframe::Frame, deck: &Deck) -> bool {
        self.bridge.foreground =
            (deck.switching.is_none() && !deck.active.is_empty()).then(|| deck.active.clone());
        let local =
            (self.open && deck.ready() && !deck.active.is_empty() && !self.has_work(&deck.active))
                .then(|| (deck.active.clone(), deck.epoch));
        let changed = self.local_owner != local;
        self.local_owner = local;
        for (owner, group) in &mut self.groups {
            // A page can navigate itself in a background tab. Reconcile it
            // before handling tabs, close or cleanup, even with the pane shut.
            for (index, tab) in group.tabs.iter_mut().enumerate() {
                if changed
                    || index != group.current
                    || self.local_owner.as_ref().is_none_or(|(id, _)| id != owner)
                {
                    tab.retire_tools();
                }
                group.dirty |= tab.reconcile_navigation();
            }
            if self.bridge.foreground.as_ref() != Some(owner) {
                for tab in &group.tabs {
                    tab.popup.close();
                    tab.downloads.invalidate();
                }
            }
        }
        let mut reveal = false;
        for _ in 0..self.bridge.queue.len() {
            let envelope = self.bridge.queue.pop_front().unwrap();
            if envelope.received.elapsed() >= Duration::from_secs(25) {
                self.bridge.replies.push(result(
                    &envelope.id,
                    failure("HOST_TIMEOUT", "Browser command expired before dispatch."),
                ));
                continue;
            }
            if self
                .bridge
                .jobs
                .iter()
                .any(|j| j.envelope.owner == envelope.owner)
            {
                self.bridge.queue.push_back(envelope);
                continue;
            }
            let owner = &envelope.owner;
            let displayed = owner == &deck.active && deck.switching.is_none();
            let known = owner == &deck.active || deck.sessions.iter().any(|s| s.id == *owner);
            if owner.is_empty() || !known {
                self.bridge.replies.push(result(&envelope.id, missing()));
                continue;
            }
            let command = &envelope.body;
            let requested = field(command, "tab_id");
            let alternate = field(command, "target_id");
            let requested = if requested.is_empty() {
                alternate
            } else {
                requested
            };
            if ["tab_id", "target_id"].iter().any(|key| {
                command
                    .get(*key)
                    .is_some_and(|v| !v.is_null() && !v.is_string())
            }) || (!alternate.is_empty() && requested != alternate)
                || requested.len() > 512
                || requested.chars().any(char::is_control)
                || (!requested.is_empty()
                    && self.groups.iter().any(|(chat, group)| {
                        chat != owner && group.tabs.iter().any(|t| t.meta.id == requested)
                    }))
            {
                self.bridge.replies.push(result(&envelope.id, missing()));
                continue;
            }
            let action = field(command, "action");
            let cleanup = envelope.cleanup_run();
            if action == "cleanup_run" && cleanup.is_none() {
                self.bridge.replies.push(result(
                    &envelope.id,
                    failure(
                        "INVALID_BROWSER_COMMAND",
                        "Invalid browser cleanup request.",
                    ),
                ));
                continue;
            }
            let group = self
                .groups
                .entry(owner.clone())
                .or_insert_with(|| Group::new(&self.profile, owner));
            // Run cleanup is local bookkeeping. Drop only the matching tabs,
            // leaving the user's page, pop-up permit and transfer intact.
            if cleanup.is_none() {
                if group.tabs.iter().any(|tab| tab.popup.active()) {
                    self.bridge.replies.push(result(
                        &envelope.id,
                        failure(
                            "GUEST_NOT_READY",
                            "Close the local pop-up before using this browser.",
                        ),
                    ));
                    continue;
                }
                for tab in &group.tabs {
                    tab.popup.cancel();
                }
                if !matches!(action, "tabs" | "state" | "downloads" | "drain_downloads") {
                    for tab in &group.tabs {
                        tab.downloads.invalidate();
                    }
                }
            }
            if action == "close_page" || cleanup.is_some() {
                let closed = group.remove_matching(|meta| match cleanup {
                    Some(run) => meta.temporary() && meta.touched_run == run,
                    None => meta.id == requested,
                });
                if !closed.is_empty() && group.tabs.is_empty() && displayed {
                    self.open = false;
                }
                let receipt = if action == "close_page" && closed.is_empty() {
                    missing()
                } else {
                    json!({"ok":true,"closed":closed,"tabs":group.rows(owner)})
                };
                self.bridge.replies.push(result(&envelope.id, receipt));
                continue;
            }
            match group.dispatch(command, requested, displayed, ctx, frame) {
                Ok(page) => {
                    if page.show {
                        self.open = true;
                        reveal = true;
                    }
                    let navigation_serial = if page.navigated || action == "new_page" {
                        group
                            .resolve(&page.tab)
                            .map(|i| group.tabs[i].tracker.borrow().serial())
                    } else {
                        None
                    };
                    self.bridge.jobs.push(Job {
                        envelope,
                        navigation_serial,
                        tab: page.tab,
                        page: None,
                        capture: None,
                        movement: page.movement,
                        navigated: page.navigated,
                    });
                }
                Err(receipt) => self.bridge.replies.push(result(&envelope.id, receipt)),
            }
        }
        reveal
    }

    pub fn finish(&mut self, ctx: &Context) -> Vec<Value> {
        let bridge = &mut self.bridge;
        for (owner, group) in &mut self.groups {
            let idle = !bridge.jobs.iter().any(|j| {
                j.envelope.owner == *owner
                    && !matches!(
                        field(&j.envelope.body, "action"),
                        "tabs" | "state" | "downloads" | "drain_downloads"
                    )
            });
            for (index, tab) in group.tabs.iter_mut().enumerate() {
                let active = self.open
                    && bridge.foreground.as_ref() == Some(owner)
                    && idle
                    && index == group.current;
                tab.update_download(
                    owner,
                    active,
                    ctx,
                    self.profile.parent().unwrap_or(&self.profile),
                );
            }
        }
        for mut job in std::mem::take(&mut bridge.jobs) {
            let receipt = if job.envelope.received.elapsed() >= Duration::from_secs(24) {
                Some(failure(
                    "HOST_TIMEOUT",
                    "The page did not become ready in time.",
                ))
            } else if let Some(group) = self.groups.get_mut(&job.envelope.owner) {
                job.poll(group, ctx)
            } else {
                Some(missing())
            };
            if let Some(receipt) = receipt {
                bridge.replies.push(result(&job.envelope.id, receipt));
            } else {
                bridge.jobs.push(job);
            }
        }
        if !bridge.queue.is_empty() || !bridge.jobs.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(32));
        }
        for (owner, group) in &mut self.groups {
            if group.dirty {
                group.save_failed =
                    Saved::write(&self.profile, owner, group.current, &group.tabs).is_err();
                group.dirty = false;
            }
        }
        std::mem::take(&mut bridge.replies)
    }
}

impl Job {
    fn poll(&mut self, group: &mut Group, ctx: &Context) -> Option<Value> {
        let owner = &self.envelope.owner;
        let command = &self.envelope.body;
        let action = field(command, "action");
        if action == "tabs" {
            return Some(json!({"ok":true,"tabs":group.rows(owner)}));
        }
        let Some(index) = group.resolve(&self.tab) else {
            return Some(missing());
        };
        let tab = &mut group.tabs[index];
        if self
            .navigation_serial
            .is_some_and(|id| tab.tracker.borrow().unsuccessful(id))
        {
            return Some(failure(
                "NAVIGATION_UNCONFIRMED",
                "Inspect this tab before navigating again.",
            ));
        }
        if tab.downloads.converted() && (self.navigated || action == "new_page") {
            return Some(failure("GUEST_NOT_READY", "The page did not load."));
        }
        if let Some(movement) = &self.movement {
            match movement.ready(tab, command["document_epoch"].as_u64()?) {
                Ok(false) => return None,
                Err(receipt) => return Some(receipt),
                Ok(true) => {}
            }
        }
        if matches!(
            action,
            "new_page" | "navigate" | "open" | "read" | "screenshot"
        ) && tab.loading.get()
            && self.capture.is_none()
        {
            return None;
        }
        if let Some(url) = tab.committed_url() {
            group.dirty |= tab.record_commit(url, false);
        }
        let target = tab.row(owner, index == group.current);
        let shown = target["shown"] == true;
        let receipt = match action {
            "new_page" => json!({"ok":true,"target":target,"shown":shown,"tabs":group.rows(owner)}),
            "activate_page" => json!({"ok":true,"target":target,"shown":shown}),
            "mark_page" => {
                json!({"ok":true,"marked":tab.meta.mark.as_deref()==command["mark"].as_str(),"target":target})
            }
            "navigate" | "open" => {
                json!({"ok":true,"state":target,"navigated":self.navigated,"already_current":!self.navigated})
            }
            "screenshot" => return snapshot::poll(&mut self.capture, tab, command, target, ctx),
            "back" | "forward" | "reload" => {
                if !self.navigated && document::validate(tab, command).is_err() {
                    return Some(document::stale());
                }
                json!({"ok":true,"state":target,"navigated":self.navigated})
            }
            "read" | "keys" | "fill" | "click" | "select" | "wait" => {
                return document::poll(&mut self.page, tab, command, target, ctx);
            }
            "state" => json!({"ok":true,"state":target,"tabs":group.rows(owner)}),
            "drain_downloads" | "downloads" => json!({"ok":true,"downloads":[]}),
            _ => failure(
                "UNSUPPORTED_BROWSER_COMMAND",
                "The native browser does not support this action.",
            ),
        };
        Some(receipt)
    }
}

#[cfg(test)]
#[path = "bridge_tests.rs"]
mod tests;

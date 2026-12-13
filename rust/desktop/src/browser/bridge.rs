use super::{Browser, Group, Saved, Storage, Tab, permitted, store};
use crate::deck::Deck;
use eframe::egui::Context;
use serde_json::{Value, json};
use std::{
    collections::{HashSet, VecDeque},
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};
use uuid::Uuid;
use wry::dpi::{LogicalPosition, LogicalSize};

#[path = "snapshot.rs"]
mod snapshot;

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
        let start = if let Some(view) = &self.view {
            view.load_url(url)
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
        self.address = if blank { String::new() } else { url.into() };
        self.loaded = self.address.clone();
        self.loading.set(self.view.is_some());
        self.document.set(self.document.get().wrapping_add(1));
        Ok(())
    }
}

#[derive(Default)]
struct PendingPage {
    tab: String,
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
                if command["reload"] == true || url != tab.loaded || tab.view.is_none() {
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

struct Read {
    result: Receiver<String>,
    document: u64,
    max_chars: usize,
}

struct Job {
    envelope: Envelope,
    tab: String,
    read: Option<Read>,
    capture: Option<snapshot::Capture>,
    navigated: bool,
}

#[derive(Default)]
pub(super) struct Bridge {
    registering: Option<String>,
    registered: bool,
    ids: HashSet<String>,
    queue: VecDeque<Envelope>,
    jobs: Vec<Job>,
    replies: Vec<Value>,
}

impl Browser {
    pub fn register(&mut self) -> Value {
        self.disconnect();
        let key = Uuid::new_v4().to_string();
        self.bridge.registering = Some(key.clone());
        json!({"type":"browser:host:register","request_id":key})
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
        self.bridge = Bridge::default();
    }

    pub fn receive(&mut self, msg: &Value) {
        if msg["type"] == "browser:host:registered" {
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
            let group = self
                .groups
                .entry(owner.clone())
                .or_insert_with(|| Group::new(&self.profile, owner));
            let action = field(command, "action");
            if matches!(action, "close_page" | "cleanup_run") {
                let run = field(command, "run_id");
                let closed = group.remove_matching(|meta| match action {
                    "close_page" => meta.id == requested,
                    _ => meta.temporary() && meta.touched_run == run,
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
                    self.bridge.jobs.push(Job {
                        envelope,
                        tab: page.tab,
                        read: None,
                        capture: None,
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
        if matches!(
            action,
            "new_page" | "navigate" | "open" | "read" | "screenshot"
        ) && tab.loading.get()
            && self.capture.is_none()
        {
            return None;
        }
        if let Some(view) = &tab.view
            && let Ok(url) = view.url()
            && permitted(&url)
            && tab.loaded != url
        {
            tab.loaded = url.clone();
            tab.address = url;
            group.dirty = true;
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
            "read" => {
                if let Some(read) = &self.read {
                    if tab.document.get() != read.document {
                        return Some(failure(
                            "STALE_DOCUMENT",
                            "The page changed during the read.",
                        ));
                    }
                    let raw = match read.result.try_recv() {
                        Ok(raw) => raw,
                        Err(TryRecvError::Empty) => return None,
                        Err(_) => {
                            return Some(failure("GUEST_NOT_READY", "Could not read this page."));
                        }
                    };
                    let Ok([url, title, text]) = serde_json::from_str::<[String; 3]>(&raw) else {
                        return Some(failure(
                            "GUEST_NOT_READY",
                            "The page returned no readable document.",
                        ));
                    };
                    if url != target["url"] {
                        return Some(failure(
                            "STALE_DOCUMENT",
                            "The page changed during the read.",
                        ));
                    }
                    let text = text.chars().take(read.max_chars).collect::<String>();
                    json!({"ok":true,"state":target,"title":title,"url":url,"text":text,"elements":[]})
                } else if let Some(view) = &tab.view {
                    let (tx, rx) = mpsc::sync_channel(1);
                    let repaint = ctx.clone();
                    let max_chars =
                        command["max_chars"].as_u64().unwrap_or(200000).min(200000) as usize;
                    let script = "[location.href,document.title.slice(0,512),(document.body?.innerText||'').slice(0,200000)]";
                    if view
                        .evaluate_script_with_callback(script, move |result| {
                            let _ = tx.try_send(result);
                            repaint.request_repaint();
                        })
                        .is_err()
                    {
                        return Some(failure(
                            "GUEST_NOT_READY",
                            "Could not inspect the web page.",
                        ));
                    }
                    self.read = Some(Read {
                        result: rx,
                        document: tab.document.get(),
                        max_chars,
                    });
                    return None;
                } else if tab.loaded.is_empty() {
                    json!({"ok":true,"text":"","title":"","url":"about:blank","elements":[],"state":target})
                } else {
                    failure(
                        "GUEST_NOT_READY",
                        "This restored address has not been loaded. Open it first.",
                    )
                }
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

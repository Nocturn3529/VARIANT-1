mod activity;
mod inline;
mod transfer;
use super::*;
use serde_json::json;
use std::{collections::HashMap, time::Instant};
use transfer::{Phase, Transfer};

// Keep the native title and buttons for the Window menu, accessibility and
// close handling. Only the background and title text move into the content.
pub(super) fn utility_viewport(builder: ViewportBuilder) -> ViewportBuilder {
    if cfg!(target_os = "macos") {
        builder
            .with_fullsize_content_view(true)
            .with_title_shown(false)
            .with_titlebar_shown(false)
            .with_titlebar_buttons_shown(true)
    } else {
        builder
    }
}

fn title_region(top: Rect, controls: f32) -> Rect {
    let left = (top.left() + 84.).min(top.right());
    Rect::from_min_max(
        pos2(left, top.top()),
        pos2((top.right() - controls).max(left), top.bottom()),
    )
}

pub(super) fn drag_title(ui: &mut Ui, area: Rect) {
    let drag = ui.interact(
        area,
        ui.scope_id().with("detached title drag"),
        Sense::drag(),
    );
    if drag.drag_started() {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
}

pub(super) fn utility_title(ui: &mut Ui, label: &str) {
    if !cfg!(target_os = "macos") {
        return;
    }
    let (top, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.), Sense::hover());
    ui.painter().rect_filled(top, 0., INK);
    ui.painter().hline(top.x_range(), top.bottom(), (1., EDGE));
    let area = title_region(top, 95.);
    drag_title(ui, area);
    crate::widgets::fit_font(ui.painter(), area, label, crate::art::semibold(12.), PAPER);
}

#[derive(Default)]
pub(crate) struct Windows {
    pub(super) supported: bool,
    entries: HashMap<String, Window>,
    inline: Option<inline::Split>,
    to_detach: Option<SidebarTransfer>,
}

// The host requires the main connection to view the target before it can transfer
// it. Keep the previous selection local and restore it only for this handoff.
struct SidebarTransfer {
    epoch: u64,
    owner: String,
    request: String,
    previous: String,
}

struct Window {
    previous: Option<String>,
    handoff: Transfer,
    view: Box<Desktop>,
    draft_moved: bool,
    reading: bool,
    focus: bool,
    dock: bool,
    quit: bool,
    check: bool,
    #[cfg(feature = "smoke")]
    capture: Option<std::path::PathBuf>,
}

pub(super) fn allowed(owner: &str, cmd: &Value) -> bool {
    if owner.is_empty()
        || cmd.get("session_id").is_some_and(|id| id != owner)
        || cmd.get("chat_id").is_some_and(|id| id != owner)
    {
        return false;
    }
    match cmd["type"].as_str() {
        Some("chat") => {
            cmd["session_id"] == owner
                && cmd.get("resume").is_none()
                && cmd.get("references").is_none()
        }
        Some(
            "cancel"
            | "chat:execution:get"
            | "chat:pause"
            | "chat:resume"
            | "chat:queue:remove"
            | "chat:queue:continue",
        ) => cmd["session_id"] == owner,
        Some("goal:current:get") => {
            cmd["session_id"] == owner
                && cmd.as_object().is_some_and(|obj| obj.len() == 3)
                && cmd["request_id"]
                    .as_str()
                    .is_some_and(|s| uuid::Uuid::parse_str(s).is_ok())
        }
        Some("chat:changes:get") => crate::deck::evidence::pinned_read(owner, cmd),
        Some("chat:session:get" | "chat:context") => cmd["id"] == owner,
        Some("children:snapshot:get" | "children:detail:get") => {
            crate::deck::children::pinned_read(owner, cmd)
        }
        Some("chat:history:before") => {
            cmd["session_id"] == owner
                && cmd.as_object().is_some_and(|v| v.len() == 4)
                && cmd["before"]
                    .as_str()
                    .is_some_and(|s| crate::local_models::hex(s, 48))
                && cmd["request_id"].as_str().is_some_and(|s| {
                    (1..=128).contains(&s.len())
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
                })
        }
        Some("clarification:list" | "clarification:response") => cmd["chat_id"] == owner,
        _ => false,
    }
}

fn scoped(owner: &str, msg: &Value) -> bool {
    if msg.get("session_id").is_some_and(|id| id != owner)
        || msg.get("chat_id").is_some_and(|id| id != owner)
    {
        return false;
    }
    match msg["type"].as_str() {
        Some("chat:session") => msg["session"]["id"] == owner && msg["navigation"].is_null(),
        Some(
            "chat:sessions" | "chat:new:result" | "chat:switch:result" | "chat:recovery"
            | "chat:recovered" | "orphaned_task",
        ) => false,
        Some(_) => msg["session_id"] == owner || msg["chat_id"] == owner,
        None => false,
    }
}

fn move_draft(source: &mut Deck, dest: &mut Deck, chat: &str) {
    if source.active == chat {
        source.agents.clear();
        source.suggestions.clear();
        source.history.clear();
        source.evidence.clear();
    }
    if dest.active == chat {
        dest.agents.clear();
        dest.suggestions.clear();
        dest.history.clear();
        dest.evidence.clear();
    }
    let Some(from) = source.chats.get_mut(chat) else {
        return;
    };
    let to = dest.chats.entry(chat.to_owned()).or_default();
    from.budget = Default::default();
    to.budget = Default::default();
    to.draft = std::mem::take(&mut from.draft);
    to.files = std::mem::take(&mut from.files);
    to.mentions = std::mem::take(&mut from.mentions);
    to.mentions.invalidate();
    to.take_rejected(from);
    from.draft_mentions = false;
}

pub(super) fn idle(view: &Desktop) -> bool {
    view.deck.ready()
        && !view.continuity.writing()
        && !view.attachments.busy()
        && !view.voice_modal_active()
        && !view.menu
        && !view.footer_ui.blocking()
        && !view.settings.open
        && !view.tasks.open
        && view.deck.library.edit.is_none()
        && (view.pinned || view.deck.recovery.status().is_none())
        && !view.deck.questions.pending(&view.deck.active)
        && view.reviews.pending.is_none()
        && view.computer.pending.is_none()
        && view
            .deck
            .current()
            .is_some_and(|c| c.pending.is_none() && c.controls_idle() && !c.mutation.writing())
}

impl Windows {
    pub(super) fn detached(&self, id: &str) -> bool {
        self.contains(id) && self.inline.as_ref().is_none_or(|s| s.owner != id)
    }

    pub(crate) fn count(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn take_quit(&mut self) -> bool {
        let mut quit = false;
        for w in self.entries.values_mut() {
            quit |= std::mem::take(&mut w.quit);
        }
        quit
    }
    pub(super) fn for_exit(&self) -> impl Iterator<Item = &Desktop> {
        self.entries.values().map(|w| w.view.as_ref())
    }
    pub(super) fn focus(&mut self, id: &str) -> bool {
        if let Some(w) = self.entries.get_mut(id) {
            w.focus = true;
            true
        } else {
            false
        }
    }

    pub(super) fn receive(&mut self, msg: &Value) {
        if let Some(id) = msg["session_id"].as_str()
            && let Some(w) = self.entries.get_mut(id)
        {
            w.handoff.receive(msg);
        }
    }

    pub(super) fn reset(&mut self, deck: &mut Deck) {
        self.inline = None;
        self.supported = false;
        self.to_detach = None;
        for (_, mut w) in self.entries.drain() {
            w.restore(deck);
        }
    }

    pub(super) fn opening(&self, id: &str) -> bool {
        self.contains(id) || self.to_detach.as_ref().is_some_and(|p| p.owner == id)
    }

    pub(super) fn request_dock(&mut self, id: &str) {
        if let Some(window) = self.entries.get_mut(id)
            && window.handoff.phase == Phase::Live
        {
            window.dock = true;
        }
    }

    pub(super) fn dockable(&self, id: &str) -> bool {
        self.entries
            .get(id)
            .is_some_and(|w| w.handoff.phase == Phase::Live)
    }

    pub(super) fn contains(&self, id: &str) -> bool {
        self.entries.contains_key(id)
    }
}

impl Window {
    fn live(&self) -> bool {
        self.handoff.phase == Phase::Live
            && self.view.pinned
            && self.draft_moved
            && self.view.link.is_some()
            && self.handoff.epoch != 0
            && self.handoff.epoch == self.view.deck.epoch
            && self.handoff.owner == self.view.deck.active
            && self.view.deck.owns_origin(&self.handoff.id)
    }

    fn restore(&mut self, main: &mut Deck) {
        let id = &self.handoff.owner;
        if self.draft_moved {
            move_draft(&mut self.view.deck, main, id);
            if let Some(chat) = main.chats.get_mut(id) {
                // A dropped acknowledgement belongs to the original ticket, even
                // when its socket is gone. Retire the socket's reads and writes
                // before the main view queries that ticket on its next hydration.
                if let Some(from) = self.view.deck.chats.get_mut(id) {
                    from.controls.disconnect();
                    chat.controls = std::mem::take(&mut from.controls);
                    if from.pending.is_some() {
                        chat.pending = from.pending.take();
                    }
                }
                chat.loaded = false;
                chat.inline_attachments = false;
                chat.draft_mentions = false;
            }
            self.draft_moved = false;
        }
        if !self.handoff.notice.is_empty() {
            main.notice = self.handoff.notice.into();
        }
    }

    fn send(&mut self, main: &Desktop, cmd: Value) {
        if !Link::send(main.link.as_ref(), self.handoff.epoch, cmd) {
            match self.handoff.phase {
                Phase::Claiming => self
                    .handoff
                    .close("Couldn’t request this window. Try again."),
                Phase::Returning => {
                    self.handoff.phase = Phase::Live;
                    self.handoff.notice = "Couldn’t request docking. Try again.";
                }
                _ => self.handoff.uncertain(),
            }
        }
    }

    fn request(&mut self, main: &Desktop, phase: Phase) {
        if let Some(cmd) = self.handoff.request(phase) {
            self.send(main, cmd)
        }
    }

    fn received(&mut self, main: &Desktop, frame: Value) {
        if self.handoff.disconnected(&frame) {
            self.handoff.receive(&frame);
            return;
        }
        if !scoped(&self.handoff.owner, &frame)
            || self.view.deck.epoch != self.handoff.epoch
            || self.view.deck.active != self.handoff.owner
            || !self.view.deck.owns_origin(&self.handoff.id)
        {
            return;
        }
        let session = frame["type"] == "chat:session";
        if self.handoff.phase == Phase::Viewing && session {
            if main.deck.active != self.handoff.owner || !idle(main) {
                self.handoff
                    .close("The active chat changed. No window opened.");
            } else {
                self.request(main, Phase::Claiming);
            }
            return;
        }
        if self.handoff.phase == Phase::Loading && self.reading && session {
            self.reading = false;
            self.handoff.phase = Phase::Live;
            self.handoff.notice = "";
        }
        if !self.live() {
            return;
        }
        if session
            && let Some(title) = frame["session"]["title"].as_str()
            && let Some(row) = self.view.deck.sessions.first_mut()
        {
            row.title = title.to_owned();
        }
        for cmd in self.view.deck.ingest(frame) {
            self.view.post(Some(cmd))
        }
    }

    fn poll(&mut self, main: &mut Desktop, ctx: &Context) {
        if self.handoff.epoch != main.deck.epoch {
            self.handoff.close("The main window reconnected.");
            return;
        }
        for _ in 0..128 {
            if self.handoff.phase == Phase::Closed {
                return;
            }
            let Some(link) = self.view.link.as_ref() else {
                break;
            };
            let event = match link.events.try_recv() {
                Ok(value) => value,
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(_) => Wire::Offline,
            };
            match event {
                Wire::Online {
                    epoch,
                    origin: id,
                    application_version: None,
                    chat_windows: false,
                    managed_capture: false,
                    #[cfg(any(target_os = "windows", target_os = "linux"))]
                        managed_browser_only: false,
                    #[cfg(any(target_os = "windows", target_os = "linux"))]
                        managed_browser_revoke: false,
                    web_search_choices: false,
                    searxng_review: false,
                    usage_summary: false,
                    performance_summary: false,
                    context_export: false,
                    service_key_review: false,
                    prewarm_review: false,
                    plugin_review: false,
                    plugin_queue: false,
                    kernel_release_review: false,
                    kernel_recent: false,
                    kernel_cell_review: false,
                    project_notebook: false,
                    turn_changes,
                    session_delete_review: false,
                    provider_recovery_edit: false,
                    automation_revision: false,
                    messaging_live: false,
                    exit_activity: false,
                    #[cfg(target_os = "macos")]
                        speech_sample: false,
                    #[cfg(target_os = "macos")]
                        speech_reply: false,
                    trial_profile,
                } if epoch == self.handoff.epoch && self.handoff.bind(id.clone()) => {
                    self.view.trial_profile = trial_profile;
                    self.view.deck.online(epoch);
                    self.view.deck.turn_changes = turn_changes && !trial_profile;
                    self.view.deck.bind_origin(&id);
                    self.view.deck.recovery.native = true;
                    self.view.post(Some(self.handoff.session()));
                }
                Wire::Frame(frame) => self.received(main, frame),
                Wire::Account(_) => (),
                _ => {
                    self.view.trial_profile = false;
                    self.view.link = None;
                    if matches!(self.handoff.phase, Phase::Connecting | Phase::Viewing) {
                        self.handoff.close("The chat window couldn’t connect.");
                    } else {
                        self.request(main, Phase::Checking);
                    }
                    break;
                }
            }
        }
        if self.handoff.phase == Phase::Closed {
            return;
        }
        if self.handoff.phase == Phase::Loading && !self.reading {
            if self.view.link.is_none() {
                self.handoff.uncertain();
            } else {
                if !self.draft_moved {
                    move_draft(&mut main.deck, &mut self.view.deck, &self.handoff.owner);
                    self.draft_moved = true;
                }
                self.reading = true;
                self.view.post(Some(self.handoff.session()));
            }
        }
        if self.handoff.phase == Phase::Live && !self.live() {
            self.handoff.uncertain();
        }
        if self.live() {
            self.view.attachments.poll(&mut self.view.deck);
        } else {
            // Never apply a read from a previous handoff, even after returning
            // to the same chat and transport epoch.
            self.view.attachments = Default::default();
        }
        if std::mem::take(&mut self.dock) && self.handoff.phase == Phase::Live {
            if idle(&self.view) {
                self.request(main, Phase::Returning)
            } else {
                self.handoff.notice = "Finish the active turn before docking this chat.";
            }
        }
        if std::mem::take(&mut self.check) && self.handoff.phase == Phase::Unconfirmed {
            self.reading = false;
            self.request(main, Phase::Checking)
        }
        if let Some(cmd) = self.handoff.expire(Instant::now()) {
            self.send(main, cmd)
        }
        if self.live()
            && (self.view.deck.questions.waiting()
                || self.view.deck.evidence.waiting()
                || self.view.deck.agents.waiting()
                || self
                    .view
                    .deck
                    .current()
                    .is_some_and(|c| c.controls_waiting()))
        {
            let cmd = self.view.deck.expire();
            self.view.post(cmd);
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        if self.handoff.phase != Phase::Live {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
    }

    fn viewport(&self) -> ViewportId {
        ViewportId::from_hash_of(("chat", &self.handoff.owner, &self.handoff.id))
    }

    fn escape(&mut self, ctx: &Context) {
        if self.dock
            || !self.live()
            || self.view.pinned_panel.is_some()
            || !self.view.draft_had_focus(ctx)
            || self.view.attachments.reviewing()
            || self.view.footer_ui.blocking()
            || self.view.deck.questions.pending(&self.handoff.owner)
            || self.view.dismiss_composer(ctx)
        {
            return;
        }
        let cmd = self.view.deck.cancel();
        self.view.post(cmd);
    }

    fn render(&mut self, ctx: &Context, quitting: bool) {
        let id = self.viewport();
        let name = self.view.deck.title().to_string();
        let builder = utility_viewport(
            ViewportBuilder::default()
                .with_title(format!("{name} · VARIANT-1"))
                .with_inner_size([745., 710.])
                .with_min_inner_size([380., 375.]),
        );
        ctx.show_viewport_immediate(id, builder, |ui, _| {
            let ctx = ui.ctx().clone();
            #[cfg(feature = "smoke")]
            self.view.manager.targets.clear();
            if ctx.input(|i| i.viewport().close_requested()) {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.dock = true;
            }
            if !self.view.footer_ui.blocking()
                && ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::W))
            {
                self.dock = true
            }
            if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Q)) {
                self.quit = true;
                ctx.request_repaint_of(ViewportId::ROOT);
            }
            if quitting {
                ui.disable();
            }
            if std::mem::take(&mut self.focus) {
                ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(ViewportCommand::Focus);
            }
            let rect = ui.max_rect();
            let top = Rect::from_min_size(rect.min, vec2(rect.width(), 44.));
            ui.painter().rect_filled(rect, 0., INK);
            ui.painter().rect_filled(
                top,
                0.,
                if cfg!(target_os = "macos") {
                    INK
                } else {
                    PANEL
                },
            );
            ui.painter().hline(top.x_range(), top.bottom(), (1., EDGE));
            let back = Rect::from_center_size(top.right_center() - vec2(66., 0.), vec2(105., 29.));
            let agents = Rect::from_center_size(back.left_center() - vec2(41., 0.), vec2(70., 29.));
            let title = if cfg!(target_os = "macos") {
                let area = title_region(top, top.right() - agents.left() + 10.);
                drag_title(ui, area);
                area
            } else {
                Rect::from_min_max(
                    top.min + vec2(16., 0.),
                    pos2(agents.left() - 10., top.bottom()),
                )
            };
            fit(ui.painter(), title, &name, 14., PAPER);
            let mut body = Rect::from_min_max(top.left_bottom(), rect.max);
            if self.live() {
                body.min.y = self.view.trial_banner(ui, body.min, body.width());
                let dock = ui.put(back, Button::new("Dock chat"));
                self.view.manager.watch("Dock chat", &dock);
                self.dock |= dock.clicked();
                if !self.handoff.notice.is_empty() {
                    fit(
                        ui.painter(),
                        Rect::from_min_size(
                            body.min + vec2(12., 0.),
                            vec2(body.width() - 24., 32.),
                        ),
                        self.handoff.notice,
                        13.,
                        MUTED,
                    );
                    body.min.y += 32.;
                }
                if self.dock || self.view.footer_ui.blocking() {
                    ui.disable()
                }
                let foot = Rect::from_min_max(body.left_bottom() - vec2(0., 25.), body.max);
                body.max.y = foot.top();
                if !self.view.window_activity(ui, agents, body) {
                    if ui.is_enabled()
                        && self.view.draft_had_focus(&ctx)
                        && !self.view.attachments.reviewing()
                        && !Popup::is_any_open(&ctx)
                        && ctx.input_mut(|i| take_key(i, Modifiers::NONE, Key::Escape))
                    {
                        self.escape(&ctx);
                    }
                    self.view.conversation(ui, body, true);
                }
                self.view.footer(ui, foot);
                #[cfg(any(windows, target_os = "linux", test))]
                if !quitting {
                    self.view.attachment_modal(&ctx, self.dock);
                }
                self.view.footer_surfaces(
                    &ctx,
                    quitting || self.dock || self.view.attachments.reviewing(),
                );
                #[cfg(feature = "smoke")]
                if let Some(path) = self.capture.take() {
                    ctx.request_screenshot(move |pixels| {
                        image::save_buffer(
                            path,
                            pixels.as_raw(),
                            pixels.width() as u32,
                            pixels.height() as u32,
                            image::ColorType::Rgba8,
                        )
                        .expect("capture fixture chat");
                    });
                }
            } else {
                ui.painter().text(
                    body.center(),
                    Align2::CENTER_CENTER,
                    "Checking window status…",
                    FontId::proportional(14.),
                    MUTED,
                );
                if self.handoff.phase == Phase::Unconfirmed {
                    self.check |= ui.put(back, Button::new("Check status")).clicked();
                }
            }
            if self.dock || self.check {
                ctx.request_repaint_of(ViewportId::ROOT)
            }
        });
    }
}

impl Desktop {
    pub(super) fn detach_from_sidebar(&mut self, ctx: &Context, id: &str) {
        if self.windows.focus(id)
            || !self.windows.supported
            || self.pinned
            || ctx.embed_viewports()
            || !self
                .deck
                .sessions
                .iter()
                .any(|row| row.id == id && !row.archived)
        {
            return;
        }
        self.list_only = false;
        if self.deck.active == id {
            self.detach(ctx);
        } else if let Some(cmd) = self.deck.navigate(Some(id)) {
            self.windows.to_detach = self
                .deck
                .switching
                .as_ref()
                .map(|(key, _)| SidebarTransfer {
                    epoch: self.deck.epoch,
                    owner: id.to_owned(),
                    request: key.clone(),
                    previous: self.deck.active.clone(),
                });
            self.post(Some(cmd));
        }
    }

    pub(super) fn finish_sidebar_detach(&mut self, ctx: &Context) {
        let Some(SidebarTransfer {
            epoch,
            owner: id,
            request,
            ..
        }) = &self.windows.to_detach
        else {
            return;
        };
        if *epoch == self.deck.epoch
            && self
                .deck
                .switching
                .as_ref()
                .is_some_and(|(key, _)| key == request)
        {
            return;
        }
        let ready = *epoch == self.deck.epoch
            && self.deck.switching.is_none()
            && *id == self.deck.active
            && !self.quit_active()
            && !self.footer_ui.blocking()
            && self
                .deck
                .sessions
                .iter()
                .any(|row| row.id == *id && !row.archived);
        if let Some(pending) = self.windows.to_detach.take()
            && ready
        {
            self.detach(ctx);
            if let Some(window) = self.windows.entries.get_mut(&pending.owner) {
                window.previous = Some(pending.previous);
            } else {
                self.restore_selection(&pending.previous);
            }
        }
    }

    fn restore_selection(&mut self, previous: &str) {
        if !previous.is_empty()
            && !self.quit_active()
            && !self.windows.contains(previous)
            && self
                .deck
                .sessions
                .iter()
                .any(|s| s.id == previous && !s.archived)
        {
            let cmd = self.deck.navigate(Some(previous));
            self.post(cmd);
        }
    }

    pub(crate) fn detach(&mut self, ctx: &Context) {
        let owner = self.deck.active.clone();
        if self.pinned
            || !self.windows.supported
            || owner.is_empty()
            || self.windows.focus(&owner)
            || ctx.embed_viewports()
        {
            return;
        }
        if !idle(self) || self.dock.dragging() {
            self.deck.notice = "Wait until this chat is idle before detaching it.".into();
            return;
        }
        #[cfg(target_os = "macos")]
        if self.browser.preferences.trace.is_some() || self.browser.preferences.busy() {
            self.deck.notice =
                "Finish the browser request or discard the trace before detaching.".into();
            return;
        }
        #[cfg(target_os = "macos")]
        if self.speech.can_stop() || self.browser_waiting() {
            self.deck.notice =
                "Finish the active speech or browser request before detaching.".into();
            return;
        }
        let epoch = self.deck.epoch;
        let Some(link) = self
            .link
            .as_ref()
            .and_then(|l| l.pin(&owner, epoch, ctx.clone()))
        else {
            self.deck.notice = "Couldn’t request a chat window. Try again.".into();
            return;
        };
        self.settings.discard_external(&mut self.deck);
        let mut view = Box::new(Self::surface(
            self.config.clone(),
            link,
            self.logo.clone(),
            true,
        ));
        view.application_version
            .clone_from(&self.application_version);
        view.deck.active = owner.clone();
        view.deck
            .sessions
            .extend(self.deck.sessions.iter().find(|s| s.id == owner).cloned());
        self.windows.entries.insert(
            owner.clone(),
            Window {
                previous: None,
                handoff: Transfer::new(owner, epoch),
                view,
                draft_moved: false,
                reading: false,
                focus: true,
                dock: false,
                quit: false,
                check: false,
                #[cfg(feature = "smoke")]
                capture: None,
            },
        );
        ctx.request_repaint();
    }

    pub(super) fn poll_windows(&mut self, ctx: &Context) {
        let mut windows = std::mem::take(&mut self.windows.entries);
        let mut restore = None;
        windows.retain(|id, w| {
            w.poll(self, ctx);
            if self.deck.active != *id
                || self.deck.switching.is_some()
                || self.deck.epoch != w.handoff.epoch
            {
                w.previous = None;
            } else if matches!(w.handoff.phase, Phase::Live | Phase::Closed) {
                restore = w.previous.take();
            }
            if w.handoff.phase != Phase::Closed {
                return true;
            }
            let refresh = w.draft_moved && self.deck.active == *id && self.deck.switching.is_none();
            w.restore(&mut self.deck);
            if refresh {
                self.post(Some(w.handoff.session()))
            }
            if self.deck.epoch > 0 {
                self.post(Some(json!({"type":"chat:sessions"})))
            }
            false
        });
        self.windows.entries = windows;
        if let Some(previous) = restore {
            self.restore_selection(&previous);
        }
        self.windows.prune_inline();
    }

    pub(super) fn window_placeholder(&mut self, ui: &mut Ui, r: Rect) -> bool {
        let Some(w) = self.windows.entries.get_mut(&self.deck.active) else {
            return false;
        };
        let mut place = sub(ui, r.shrink(8.), ("detached", &self.deck.active));
        place.vertical_centered(|ui| {
            ui.add_space((r.height() * 0.42 - 50.).max(12.));
            if w.handoff.phase == Phase::Unconfirmed {
                ui.label(w.handoff.notice);
                w.check |= ui.button("Check status").clicked();
            } else if !w.draft_moved {
                ui.weak("Opening chat window…");
            } else {
                ui.heading("This chat is open in another window");
                ui.weak(w.activity_summary());
                ui.add_space(5.);
                let focus = ui.button("Focus window");
                self.manager.watch("Focus window", &focus);
                w.focus |= focus.clicked();
                if ui
                    .add_enabled(w.can_show_activity(), Button::new("View activity"))
                    .clicked()
                {
                    w.show_activity();
                }
                let dock = ui.add_enabled(w.handoff.phase == Phase::Live, Button::new("Dock chat"));
                self.manager.watch("Dock chat", &dock);
                w.dock |= dock.clicked();
            }
        });
        if w.check || w.dock || (w.focus && w.draft_moved) {
            ui.ctx().request_repaint()
        }
        true
    }

    pub(super) fn show_windows(&mut self, ctx: &Context) {
        let quitting = self.quit_active();
        for (id, window) in &mut self.windows.entries {
            if window.draft_moved && !self.windows.inline.as_ref().is_some_and(|s| s.owner == *id) {
                window.render(ctx, quitting)
            }
        }
    }
}

#[cfg(feature = "smoke")]
impl Windows {
    pub(crate) fn input_id(&self, owner: &str) -> Option<ViewportId> {
        self.entries
            .get(owner)
            .filter(|w| w.live() && self.detached(owner))
            .map(Window::viewport)
    }
    pub(crate) fn active(&mut self, owner: &str) -> Option<&mut Desktop> {
        let w = self.entries.get_mut(owner)?;
        if w.live() && w.view.deck.ready() {
            assert_eq!(w.view.deck.active, owner);
            assert!(w.view.pinned && w.draft_moved);
            Some(&mut w.view)
        } else {
            None
        }
    }
    pub(crate) fn capture(&mut self, owner: &str, path: std::path::PathBuf) {
        self.entries.get_mut(owner).unwrap().capture = Some(path);
    }
    pub(crate) fn request_close(&self, ctx: &Context, owner: &str) {
        ctx.send_viewport_cmd_to(self.entries[owner].viewport(), ViewportCommand::Close);
    }

    pub(crate) fn close(&mut self, owner: &str) {
        self.entries.get_mut(owner).unwrap().dock = true;
    }
    pub(crate) fn disconnect(&mut self, owner: &str) {
        self.entries[owner].view.link.as_ref().unwrap().interrupt();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deck::attachments::File;

    #[test]
    fn utility_chrome_preserves_the_system_title_and_keeps_drag_off_controls() {
        let builder = utility_viewport(ViewportBuilder::default().with_title("Overview"));
        assert_eq!(builder.title.as_deref(), Some("Overview"));
        if cfg!(target_os = "macos") {
            assert_eq!(builder.title_shown, Some(false));
            assert_eq!(builder.titlebar_shown, Some(false));
            assert_eq!(builder.titlebar_buttons_shown, Some(true));
            assert_eq!(builder.fullsize_content_view, Some(true));
        } else {
            assert_eq!(builder.titlebar_shown, None);
        }
        for (width, buttons) in [(380., 210.), (460., 85.), (960., 85.)] {
            let top = Rect::from_min_size(pos2(3., 2.), vec2(width, 34.));
            let drag = title_region(top, buttons);
            assert!(drag.is_positive());
            assert!(drag.left() >= top.left() + 84.);
            assert!(drag.right() <= top.right() - buttons);
        }
    }

    #[test]
    fn transfer_moves_the_one_draft_and_files_without_changing_another_chat() {
        let mut main = Deck::default();
        let mut pin = Deck::default();
        let c = main.chats.entry("first".into()).or_default();
        c.draft = "Draft".into();
        c.budget = crate::deck::budget::Budget::Invalid;
        c.files
            .add(vec![
                File::from_bytes("memo.txt", b"private".to_vec()).unwrap(),
            ])
            .unwrap();
        main.chats.entry("second".into()).or_default().draft = "Other".into();
        move_draft(&mut main, &mut pin, "first");
        assert!(main.chats["first"].draft.is_empty() && main.chats["first"].files.is_empty());
        assert_eq!(
            main.chats["first"].budget,
            crate::deck::budget::Budget::Initial
        );
        assert_eq!(
            pin.chats["first"].budget,
            crate::deck::budget::Budget::Initial
        );
        assert_eq!(pin.chats["first"].draft, "Draft");
        assert_eq!(pin.chats["first"].files.items().len(), 1);
        pin.chats
            .get_mut("first")
            .unwrap()
            .draft
            .push_str(" edited");
        move_draft(&mut pin, &mut main, "first");
        assert!(pin.chats["first"].draft.is_empty() && pin.chats["first"].files.is_empty());
        assert_eq!(main.chats["first"].draft, "Draft edited");
        assert_eq!(main.chats["first"].files.items().len(), 1);
        assert_eq!(main.chats["second"].draft, "Other");
    }

    #[test]
    fn pinned_window_rejects_navigation_changes_and_foreign_chat_frames() {
        assert!(!allowed(
            "A",
            &json!({"type":"chat","session_id":"A","references":[{}]})
        ));
        assert!(allowed("A", &json!({"type":"chat","session_id":"A"})));
        assert!(allowed("A", &json!({"type":"cancel","session_id":"A"})));
        let mut agents = json!({"type":"children:snapshot:get","session_id":"A","request_id":uuid::Uuid::new_v4().to_string(),"limit":100});
        assert!(allowed("A", &agents));
        assert!(!allowed("B", &agents));
        agents["type"] = "children:detail:get".into();
        agents["child_id"] = "child_one".into();
        assert!(!allowed("A", &agents));
        agents["limit"] = 50.into();
        assert!(allowed("A", &agents));
        agents["confirm"] = true.into();
        assert!(!allowed("A", &agents));
        for kind in [
            "chat:session:new",
            "chat:sessions",
            "chat:session:switch",
            "chat:window:detach",
            "voice:transcribe",
            "chat:recovery:get",
            "mode:set",
        ] {
            assert!(!allowed(
                "A",
                &json!({"type":kind,"id":"A","session_id":"A"})
            ));
        }
        assert!(!allowed(
            "A",
            &json!({"type":"chat","session_id":"A","resume":true})
        ));
        assert!(!allowed(
            "A",
            &json!({"type":"chat","session_id":"A","chat_id":"B"})
        ));
        assert!(!allowed("A", &json!({"type":"chat:session:get","id":"B"})));
        let before = json!({"type":"chat:history:before","request_id":"p:1","session_id":"A","before":"f".repeat(48)});
        assert!(allowed("A", &before));
        assert!(!allowed("B", &before));
        for (field, value) in [
            ("before", "oops"),
            ("request_id", ""),
            ("chat_id", "A"),
            ("text", "unsafe"),
        ] {
            let mut bad = before.clone();
            bad[field] = value.into();
            assert!(!allowed("A", &bad));
        }
        let reply = json!({"type":"chat:history:page","session_id":"A"});
        assert!(scoped("A", &reply));
        assert!(!scoped("B", &reply));
        assert!(!scoped(
            "A",
            &json!({"type":"chat:session","session":{"id":"B"}})
        ));
        assert!(!scoped(
            "A",
            &json!({"type":"chat:session","session":{"id":"A"},"navigation":{"effective_id":"A"}})
        ));
        assert!(!scoped(
            "A",
            &json!({"type":"chat:session","session":{"id":"A"},"session_id":"B"})
        ));
        assert!(!scoped("A", &json!({"type":"done","session_id":"B"})));
        assert!(scoped(
            "A",
            &json!({"type":"chat:session","session":{"id":"A"}})
        ));
    }
}

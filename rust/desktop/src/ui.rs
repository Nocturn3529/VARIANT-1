use crate::{
    art::*,
    deck::{Deck, Outcome, Step},
    host::Config,
    transport::{Event as Wire, Link},
    widgets::*,
};
use eframe::egui::*;
use serde_json::Value;
use std::time::Duration;

#[derive(Clone, Copy, Debug)]
struct Columns {
    history: f32,
    chat: f32,
    detail: f32,
}

impl Columns {
    fn compact(width: f32, panel: bool) -> bool {
        width < if panel { 920. } else { 700. }
    }

    fn fit(width: f32, sidebar: bool, show_list: bool, web: bool, inspector: bool) -> Self {
        let compact = Self::compact(width, web || inspector);
        if compact && show_list {
            return Self {
                history: width,
                chat: 0.,
                detail: 0.,
            };
        }
        let history = if !compact && sidebar { 215. } else { 0. };
        let left = width - history;
        let detail = if web || inspector {
            let min = if web { 260. } else { 212. };
            let preferred = if web { (width * 0.36).max(320.) } else { 310. };
            if left < min + 330. {
                left
            } else {
                (left - 330.).min(preferred)
            }
        } else {
            0.
        };
        Self {
            history,
            chat: left - detail,
            detail,
        }
    }
}

pub struct Desktop {
    pub deck: Deck,
    link: Option<Link>,
    config: Config,
    pub failure: Option<String>,
    logo: TextureHandle,
    sidebar: bool,
    list_only: bool,
    inspector: bool,
    #[cfg(target_os = "macos")]
    pub browser: crate::browser::Browser,
    pub menu: bool,
    settings: bool,
    pub filter: String,
    search: String,
    animate: bool,
    focus_search: bool,
    focus_model: bool,
    highlight: Option<usize>,
    #[cfg(feature = "smoke")]
    pub model_rows: Vec<(usize, Rect)>,
    pub composer: Rect,
    pub send: Rect,
    pub model: Rect,
    #[cfg(feature = "smoke")]
    smoke: Option<crate::smoke::Smoke>,
}

impl Desktop {
    pub fn new(ctx: &Context, config: Config) -> Self {
        let mut visuals = Visuals::dark();
        visuals.panel_fill = INK;
        visuals.window_fill = Color32::from_gray(23);
        visuals.extreme_bg_color = INK;
        visuals.selection.bg_fill = Color32::from_rgb(48, 73, 30);
        visuals.selection.stroke = Stroke::new(1., PAPER);
        visuals.widgets.noninteractive.fg_stroke.color = PAPER;
        ctx.set_visuals(visuals);
        ctx.global_style_mut(|s| {
            s.spacing.item_spacing = vec2(7., 6.);
            s.spacing.button_padding = vec2(9., 5.);
            s.text_styles
                .insert(TextStyle::Body, FontId::proportional(14.));
            s.text_styles
                .insert(TextStyle::Button, FontId::proportional(13.));
        });
        Self {
            deck: Deck::default(),
            link: Some(Link::launch(config.clone(), ctx.clone())),
            #[cfg(target_os = "macos")]
            browser: crate::browser::Browser::new(&config.data),
            config,
            failure: None,
            sidebar: true,
            list_only: false,
            inspector: false,
            menu: false,
            settings: false,
            filter: String::new(),
            search: String::new(),
            animate: true,
            focus_search: false,
            focus_model: false,
            highlight: None,
            #[cfg(feature = "smoke")]
            model_rows: Vec::new(),
            logo: logo(ctx),
            composer: Rect::NOTHING,
            send: Rect::NOTHING,
            model: Rect::NOTHING,
            #[cfg(feature = "smoke")]
            smoke: crate::smoke::Smoke::load(),
        }
    }

    pub fn post(&mut self, cmd: Option<Value>) {
        if let Some(value) = cmd
            && !self
                .link
                .as_ref()
                .is_some_and(|link| link.send(self.deck.epoch, value.clone()))
        {
            self.deck.failed_send(&value)
        }
    }
    pub fn change(&mut self, id: Option<&str>) {
        let cmd = self.deck.navigate(id);
        self.post(cmd);
        self.menu = false;
        self.list_only = false;
        self.filter.clear();
    }
    fn web_open(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.browser.open
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }
    fn toggle_list(&mut self, width: f32, search: bool) {
        if Columns::compact(width, self.web_open() || self.inspector) {
            self.list_only = search || !self.list_only;
        } else {
            self.sidebar = search || !self.sidebar;
        }
        self.menu = false;
        self.focus_search = search;
    }
    fn tick(&mut self, ctx: &Context) {
        for _ in 0..256 {
            let Some(event) = self.link.as_ref().and_then(|l| l.events.try_recv().ok()) else {
                break;
            };
            match event {
                Wire::Online(epoch) => {
                    let cmd = self.deck.online(epoch);
                    self.post(Some(cmd));
                    #[cfg(target_os = "macos")]
                    {
                        let register = self.browser.register();
                        self.post(Some(register));
                    }
                }
                Wire::Frame(value) => {
                    #[cfg(target_os = "macos")]
                    if self.browser.registration_unavailable(&value) {
                        continue;
                    }
                    #[cfg(target_os = "macos")]
                    if matches!(
                        value["type"].as_str(),
                        Some("browser:host:registered" | "browser:host:command")
                    ) {
                        self.browser.receive(&value);
                        continue;
                    }
                    let refresh = self.inspector
                        && matches!(value["type"].as_str(), Some("run:settled" | "chat:session"));
                    for cmd in self.deck.ingest(value) {
                        self.post(Some(cmd));
                    }
                    if refresh {
                        let request = self.deck.inventory();
                        self.post(request);
                    }
                }
                Wire::Offline => {
                    #[cfg(target_os = "macos")]
                    self.browser.disconnect();
                    self.deck.offline();
                    self.menu = false
                }
                Wire::Failed(reason) => {
                    #[cfg(target_os = "macos")]
                    self.browser.disconnect();
                    self.failure = Some(reason);
                    self.deck.offline();
                    self.menu = false
                }
            }
        }
        if self.deck.switching.is_some()
            || self.deck.setting.is_some()
            || self.deck.questions.waiting()
        {
            let command = self.deck.expire();
            self.post(command);
            ctx.request_repaint_after(Duration::from_millis(400));
        }
    }
    fn keyboard(&mut self, ctx: &Context, width: f32) {
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::N)) {
            self.change(None)
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::K)) {
            self.toggle_list(width, true)
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::B)) {
            self.toggle_list(width, false)
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Comma)) {
            self.settings = !self.settings
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Q)) {
            ctx.send_viewport_cmd(ViewportCommand::Close)
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            if self.settings {
                self.settings = false
            } else if self.menu {
                self.menu = false
            } else if !self.search.is_empty() {
                self.search.clear()
            } else if self.list_only {
                self.list_only = false
            } else if self.deck.current().is_some_and(|c| c.pending.is_some()) {
                let cmd = self.deck.cancel();
                self.post(cmd);
            }
        }
    }

    fn top(&mut self, ui: &mut Ui, r: Rect) {
        let drag = ui.interact(r, Id::unique("title area"), Sense::drag());
        if drag.drag_started() {
            ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag)
        }
        let mid = if r.width() > 790. {
            r.center().x
        } else {
            r.left() + 138.
        };
        let bar = Rect::from_center_size(pos2(mid, r.center().y), vec2(99., 28.));
        if r.width() > 790. {
            ui.painter()
                .rect(bar, 5., PANEL, Stroke::new(1., EDGE), StrokeKind::Inside);
        }
        let button = |i: f32| {
            Rect::from_center_size(
                pos2(bar.left() + 17. + i * 32., bar.center().y),
                vec2(29., 24.),
            )
        };
        if tool(
            ui,
            "Toggle conversations",
            button(0.),
            Icon::Sidebar,
            if Columns::compact(r.width(), self.web_open() || self.inspector) {
                self.list_only
            } else {
                self.sidebar
            },
        )
        .clicked()
        {
            self.toggle_list(r.width(), false)
        }
        if tool(
            ui,
            "Conversation details",
            button(1.),
            Icon::Dock,
            self.inspector,
        )
        .clicked()
        {
            self.inspector = !self.inspector;
            if self.inspector {
                let request = self.deck.inventory();
                self.post(request);
            }
            self.list_only = false;
            self.menu = false;
            #[cfg(target_os = "macos")]
            if self.inspector {
                self.browser.open = false;
            }
        }
        if tool(ui, "Search conversations", button(2.), Icon::Search, false).clicked() {
            self.toggle_list(r.width(), true)
        }
        let right = |i: f32| {
            Rect::from_center_size(r.right_center() - vec2(22. + i * 34., 0.), vec2(29., 26.))
        };
        if tool(ui, "Settings", right(0.), Icon::Gear, self.settings).clicked() {
            self.settings = !self.settings
        }
        if tool(ui, "New chat", right(1.), Icon::Plus, false).clicked() {
            self.change(None)
        }
        #[cfg(target_os = "macos")]
        if tool(ui, "Browser", right(2.), Icon::Globe, self.browser.open).clicked() {
            self.browser.open = !self.browser.open;
            self.list_only = false;
            self.menu = false;
            if self.browser.open {
                self.inspector = false;
            }
        }
    }

    fn history(&mut self, ui: &mut Ui, r: Rect) {
        let p = ui.painter().clone();
        wordmark(&p, &self.logo, pos2(r.left() + 72., r.top() + 14.), 119.);
        let area = |y, h| Rect::from_min_size(r.min + vec2(10., y), vec2(r.width() - 20., h));
        let new = area(39., 31.);
        let response = ui.interact(new, Id::unique("new-chat"), Sense::click());
        if response.hovered() {
            p.rect_filled(new, 5., EDGE);
        }
        symbol(&p, new.left_center() + vec2(15., 0.), Icon::Plus, PAPER);
        label(
            &p,
            new.left_center() + vec2(31., 0.),
            "New chat",
            13.5,
            PAPER,
        );
        p.text(
            new.right_center() - vec2(9., 0.),
            Align2::RIGHT_CENTER,
            if cfg!(target_os = "macos") {
                "⌘ N"
            } else {
                "Ctrl N"
            },
            FontId::proportional(11.),
            MUTED,
        );
        if response.on_hover_cursor(CursorIcon::PointingHand).clicked() {
            self.change(None)
        }
        let search = area(83., 33.);
        p.rect_filled(search, 6., INK);
        symbol(
            &p,
            search.left_center() + vec2(15., 0.),
            Icon::Search,
            MUTED,
        );
        let field = ui.put(
            Rect::from_min_max(search.min + vec2(28., 6.), search.max - vec2(4., 4.)),
            TextEdit::singleline(&mut self.search)
                .hint_text("Search conversations")
                .font(FontId::proportional(12.))
                .frame(Frame::NONE),
        );
        if self.focus_search {
            field.request_focus();
            self.focus_search = false;
        }
        let mut section = sub(
            ui,
            Rect::from_min_max(
                pos2(r.left() + 6., search.bottom() + 18.),
                r.max - vec2(6., 6.),
            ),
            "sidebar",
        );
        let query = self.search.trim().to_lowercase();
        let mut select = None;
        ScrollArea::vertical()
            .id_salt("history")
            .auto_shrink([false, false])
            .show(&mut section, |ui| {
                let mut last = String::new();
                for session in &self.deck.sessions {
                    if !session.title.to_lowercase().contains(&query) {
                        continue;
                    }
                    let group = if session.pinned {
                        "Pinned"
                    } else if !session.project.is_empty() {
                        &session.project
                    } else {
                        "Conversations"
                    };
                    if group != last {
                        if !last.is_empty() {
                            ui.add_space(10.)
                        }
                        ui.horizontal(|ui| {
                            ui.add_space(9.);
                            ui.label(
                                RichText::new(group.to_uppercase())
                                    .size(10.5)
                                    .color(MUTED)
                                    .strong(),
                            );
                        });
                        last = group.into();
                    }
                    let (item, hit) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 31.), Sense::click());
                    let selected = session.id == self.deck.active;
                    let p = ui.painter();
                    if selected || hit.hovered() {
                        p.rect_filled(item, 4., Color32::from_gray(if selected { 35 } else { 29 }));
                    }
                    if selected {
                        p.rect_filled(
                            Rect::from_center_size(
                                item.left_center() + vec2(1., 0.),
                                vec2(2., 18.),
                            ),
                            1.,
                            PAPER,
                        );
                    }
                    if self.deck.questions.pending(&session.id) {
                        p.text(
                            item.right_center() - vec2(12., 0.),
                            Align2::CENTER_CENTER,
                            "?",
                            FontId::proportional(15.),
                            GREEN,
                        );
                    } else if self
                        .deck
                        .chats
                        .get(&session.id)
                        .is_some_and(|c| c.pending.is_some())
                    {
                        p.circle_filled(item.right_center() - vec2(12., 0.), 3., GREEN);
                    }
                    fit(
                        p,
                        Rect::from_min_max(item.min + vec2(10., 0.), item.max - vec2(19., 0.)),
                        &session.title,
                        13.,
                        if selected {
                            PAPER
                        } else {
                            Color32::from_gray(195)
                        },
                    );
                    hit.widget_info(|| WidgetInfo::labeled(Role::Button, true, &session.title));
                    if hit.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                        select = Some(session.id.clone());
                    }
                }
                if !query.is_empty() && last.is_empty() {
                    ui.weak("No conversations found");
                }
            });
        if let Some(id) = select {
            self.change(Some(&id));
        }
    }

    fn footer(&mut self, ui: &mut Ui, r: Rect) {
        let p = ui.painter();
        p.rect_filled(r, 0., INK);
        let connected = self.deck.epoch > 0;
        let center = r.left_center() + vec2(17., 0.);
        symbol(
            p,
            center,
            Icon::Pulse,
            if connected { MUTED } else { Color32::LIGHT_RED },
        );
        label(
            p,
            center + vec2(14., 0.),
            if connected {
                if self.config.is_rust() {
                    "Rust host"
                } else {
                    "Python host"
                }
            } else {
                "Offline"
            },
            11.,
            MUTED,
        );
        let status = if self.deck.current().is_some_and(|c| c.pending.is_some()) {
            "Working"
        } else {
            "Ready"
        };
        if connected {
            label(
                p,
                center + vec2(102., 0.),
                status,
                11.,
                if status == "Working" { GREEN } else { MUTED },
            );
        }
        p.text(
            r.right_center() - vec2(12., 0.),
            Align2::RIGHT_CENTER,
            "VARIANT-1    /    Native",
            FontId::proportional(11.),
            MUTED,
        );
    }

    fn details(&mut self, ui: &mut Ui, r: Rect) {
        let mut detail = sub(ui, r.shrink2(vec2(15., 12.)), "inspector");
        detail.horizontal(|ui| {
            ui.strong("Conversation");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("Close").clicked() {
                    self.inspector = false
                }
            })
        });
        detail.add_space(6.);
        detail.heading(self.deck.title());
        if let Some(item) = self.deck.sessions.iter().find(|s| s.id == self.deck.active)
            && !item.project.is_empty()
        {
            detail.weak(&item.project);
        }
        if let Some(chat) = self.deck.current() {
            detail.add_space(14.);
            detail.separator();
            detail.weak("Model");
            detail.label(chat.model_label());
            if let Some(name) = chat.route["provider"].as_str() {
                detail.weak(name);
            }
            detail.add_space(10.);
            detail.weak("Last request");
            if let Some((used, limit)) = chat.context {
                detail.label(format!("{used} of {limit} tokens"));
                detail.add(
                    ProgressBar::new((used as f32 / limit as f32).min(1.))
                        .fill(GREEN)
                        .desired_height(4.),
                );
            } else {
                detail.label("No usage reported yet.");
            }
            detail.add_space(14.);
            detail.weak("Session");
            detail.label(format!("{} messages", chat.lines.len()));
            if let Some((pid, generation)) = self.deck.workers.get(&self.deck.active) {
                detail.label(format!("Python process {pid} · generation {generation}"));
            } else if let Some(generation) = chat.runtime["kernel_generation"].as_u64() {
                detail.label(format!("Python kernel · generation {generation}"));
            }
            if detail.small_button("Refresh processes").clicked() {
                let request = self.deck.inventory();
                self.post(request);
            }
        }
    }

    fn conversation(&mut self, ui: &mut Ui, r: Rect) {
        let rect = r.shrink2(vec2(16., 0.));
        let w = rect.width().min(760.);
        let box_rect = Rect::from_center_size(rect.center_bottom() - vec2(0., 68.), vec2(w, 108.));
        let active = self.deck.active.clone();
        let notice = self
            .failure
            .as_deref()
            .or_else(|| (!self.deck.notice.is_empty()).then_some(self.deck.notice.as_str()))
            .or_else(|| {
                self.deck
                    .current()
                    .and_then(|c| (!c.notice.is_empty()).then_some(c.notice.as_str()))
            })
            .or_else(|| (self.deck.epoch == 0).then_some("Connecting to the local host…"));
        let mut top = box_rect.top() - 10.;
        if let Some(text) = notice {
            let line = Rect::from_min_size(box_rect.min - vec2(0., 38.), vec2(w, 31.));
            ui.painter().rect_filled(line, 5., Color32::from_gray(26));
            fit(
                ui.painter(),
                Rect::from_min_max(line.min + vec2(10., 0.), line.max - vec2(80., 0.)),
                text,
                12.,
                PAPER,
            );
            top = line.top() - 6.;
            let retry = self.failure.is_some();
            if self.deck.epoch != 0 || retry {
                let action =
                    Rect::from_center_size(line.right_center() - vec2(39., 0.), vec2(68., 23.));
                if ui
                    .put(
                        action,
                        Button::new(if retry { "Retry" } else { "Dismiss" }).small(),
                    )
                    .clicked()
                {
                    if retry {
                        self.link.take();
                        self.link = Some(Link::launch(self.config.clone(), ui.ctx().clone()));
                        self.failure = None
                    }
                    self.deck.notice.clear();
                    if let Some(c) = self.deck.chats.get_mut(&active) {
                        c.notice.clear();
                    }
                }
            }
        }
        let ask_bounds = Rect::from_min_max(
            pos2(box_rect.left(), rect.top() + 5.),
            pos2(box_rect.right(), top),
        );
        let (top, answer) = self
            .deck
            .questions
            .show(ui, &active, ask_bounds, self.deck.ready());
        self.post(answer);
        let content = Rect::from_min_max(
            pos2(rect.left(), rect.top()),
            pos2(rect.right(), top.max(rect.top())),
        );
        if let Some(chat) = self.deck.current()
            && (!chat.lines.is_empty() || chat.pending.is_some())
        {
            let mut area = sub(ui, content, ("messages", &active));
            ScrollArea::vertical()
                .id_salt(("thread", &active))
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show(&mut area, |ui| {
                    let width = ui.available_width().min(760.);
                    let left = (ui.available_width() - width) * 0.5;
                    ui.add_space(22.);
                    ui.horizontal_top(|ui| {
                        ui.add_space((left - 7.).max(0.));
                        ui.vertical(|ui| {
                            ui.set_width(width);
                            for line in &chat.lines {
                                activity(ui, &line.steps);
                                bubble(ui, line.user, &line.text, width);
                            }
                            if let Some(turn) = &chat.pending {
                                bubble(ui, true, &turn.text, width);
                                activity(ui, &turn.steps);
                                bubble(ui, false, &turn.reply, width);
                                ui.horizontal(|ui| {
                                    ui.add(Spinner::new().size(12.).color(GREEN));
                                    ui.weak(if turn.stopping {
                                        "Stopping…"
                                    } else {
                                        "Working…"
                                    });
                                });
                            }
                            ui.add_space(16.);
                        });
                    });
                });
        } else {
            welcome(
                ui,
                Rect::from_min_max(r.min, pos2(r.right(), top)),
                &self.logo,
                self.animate,
            );
        }
        self.composer = box_rect;
        let focus = Id::unique(("draft", &active));
        let p = ui.painter().clone();
        let engaged = ui.memory(|m| m.has_focus(focus));
        p.rect(
            box_rect,
            17.,
            Color32::from_gray(23),
            Stroke::new(1., Color32::from_gray(if engaged { 79 } else { 54 })),
            StrokeKind::Inside,
        );
        let input = Rect::from_min_max(
            box_rect.min + vec2(16., 12.),
            box_rect.right_top() + vec2(-16., 55.),
        );
        let ready = self.deck.ready();
        let waiting = self.deck.current().is_some_and(|c| c.pending.is_some());
        let send_enabled = ready
            && !self.deck.questions.pending(&active)
            && self
                .deck
                .current()
                .is_some_and(|c| !c.draft.trim().is_empty());
        let enter = engaged
            && !self.menu
            && !self.settings
            && !waiting
            && send_enabled
            && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
        if let Some(chat) = self.deck.chats.get_mut(&active) {
            let mut editor = sub(ui, input, ("editor", &active));
            ScrollArea::vertical()
                .id_salt("draft-scroll")
                .auto_shrink([false, true])
                .show(&mut editor, |ui| {
                    ui.add(
                        TextEdit::multiline(&mut chat.draft)
                            .id(focus)
                            .font(FontId::proportional(15.))
                            .desired_width(f32::INFINITY)
                            .desired_rows(2)
                            .frame(Frame::NONE)
                            .hint_text("Ask VARIANT-1 anything…")
                            .return_key(KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter)),
                    );
                });
        }
        let center = box_rect.left_bottom() + vec2(14., -28.);
        let label_text = self
            .deck
            .current()
            .map_or_else(|| "Choose model".into(), |c| c.model_label());
        let model_w = (label_text.chars().count() as f32 * 6.4 + 60.)
            .clamp(113., 256.)
            .min((w - 108.).max(88.));
        self.model = Rect::from_center_size(center + vec2(model_w * 0.5, 0.), vec2(model_w, 31.));
        let hit = ui
            .interact(self.model, Id::unique("select-model"), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        hit.widget_info(|| WidgetInfo::labeled(Role::Button, ready, "Select model"));
        p.rect(
            self.model,
            8.,
            Color32::from_gray(if hit.hovered() { 42 } else { 33 }),
            Stroke::new(1., Color32::from_gray(54)),
            StrokeKind::Inside,
        );
        symbol(&p, center + vec2(17., 0.), Icon::Model, PAPER);
        symbol(
            &p,
            self.model.right_center() - vec2(15., 0.),
            Icon::Chevron,
            MUTED,
        );
        fit(
            &p,
            Rect::from_min_max(
                self.model.min + vec2(32., 0.),
                self.model.max - vec2(23., 0.),
            ),
            &label_text,
            12.5,
            PAPER,
        );
        if hit.clicked() && ready && !waiting {
            self.menu = !self.menu;
            self.focus_model = true;
            self.highlight = None;
            self.filter.clear();
        }
        self.send =
            Rect::from_center_size(box_rect.right_bottom() - vec2(29., 28.), vec2(35., 35.));
        if self.send.left() - self.model.right() > 90. {
            let usage =
                Rect::from_center_size(self.model.right_center() + vec2(46., 0.), vec2(86., 28.));
            let fraction = self
                .deck
                .current()
                .and_then(|c| c.context.map(|(u, l)| u as f32 / l as f32));
            let dot = usage.left_center() + vec2(15., 0.);
            p.circle_stroke(dot, 5.6, Stroke::new(2.5, Color32::from_gray(68)));
            if let Some(amount) = fraction {
                let points = (0..=22)
                    .map(|i| {
                        dot + Vec2::angled(
                            std::f32::consts::TAU * (amount.min(1.) * i as f32 / 22. - 0.25),
                        ) * 5.6
                    })
                    .collect();
                p.add(Shape::line(points, Stroke::new(2.5, GREEN)));
            }
            let text = fraction.map_or_else(|| "Context".into(), |f| format!("{:.1}%", 100. * f));
            label(&p, dot + vec2(13., 0.), &text, 11.5, MUTED);
            if ui
                .interact(usage, Id::unique("usage"), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text("Context used on the last model request")
                .clicked()
            {
                self.inspector = !self.inspector;
                #[cfg(target_os = "macos")]
                if self.inspector {
                    self.browser.open = false;
                }
            }
        }
        let hit = ui
            .interact(self.send, Id::unique("submit"), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        hit.widget_info(|| {
            WidgetInfo::labeled(
                Role::Button,
                send_enabled || waiting,
                if waiting { "Stop" } else { "Send" },
            )
        });
        p.circle_filled(
            self.send.center(),
            17.5,
            if send_enabled || waiting {
                PAPER
            } else {
                Color32::from_gray(55)
            },
        );
        if waiting {
            p.rect_filled(
                Rect::from_center_size(self.send.center(), Vec2::splat(12.)),
                2.,
                INK,
            );
        } else {
            symbol(
                &p,
                self.send.center(),
                Icon::Send,
                if send_enabled { INK } else { MUTED },
            );
        }
        if waiting && hit.clicked() {
            let cmd = self.deck.cancel();
            self.post(cmd);
        } else if enter || hit.clicked() && send_enabled {
            let cmd = self.deck.submit();
            self.post(cmd);
            ui.memory_mut(|m| m.request_focus(focus));
        }
        if self.menu {
            self.picker(ui);
        }
    }

    fn picker(&mut self, ui: &mut Ui) {
        let w = self.composer.width().min(427.);
        let height = (self.composer.top() - 55.).clamp(132., 396.);
        let at = pos2(self.composer.left(), self.composer.top() - 7.);
        let mut choose = None;
        #[cfg(feature = "smoke")]
        self.model_rows.clear();
        let area = Area::new(Id::unique("model picker"))
            .fade_in(false)
            .pivot(Align2::LEFT_BOTTOM)
            .fixed_pos(at)
            .order(Order::Foreground)
            .show(ui.ctx(), |ui| {
                Frame::new()
                    .fill(Color32::from_gray(24))
                    .corner_radius(12)
                    .stroke((1., Color32::from_gray(61)))
                    .inner_margin(11)
                    .show(ui, |ui| {
                        ui.set_width(w - 24.);
                        let (up, down, enter) = ui.input_mut(|i| {
                            (
                                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                                i.consume_key(Modifiers::NONE, Key::Enter),
                            )
                        });
                        let entry = ui.add(
                            TextEdit::singleline(&mut self.filter)
                                .font(FontId::proportional(14.))
                                .desired_width(f32::INFINITY)
                                .hint_text("Search models or providers"),
                        );
                        if self.focus_model {
                            entry.request_focus();
                            self.focus_model = false
                        }
                        let terms = self.filter.to_lowercase();
                        let matches = self
                            .deck
                            .catalog
                            .iter()
                            .enumerate()
                            .filter(|(_, c)| c.matches(&terms))
                            .collect::<Vec<_>>();
                        if entry.changed() || up || down || enter {
                            let enabled = matches
                                .iter()
                                .filter_map(|(i, c)| c.disabled_reason.is_none().then_some(*i))
                                .collect::<Vec<_>>();
                            let previous = enabled.iter().position(|i| Some(*i) == self.highlight);
                            let position = match previous {
                                _ if entry.changed() => 0,
                                Some(n) if down => (n + 1).min(enabled.len() - 1),
                                Some(n) if up => n.saturating_sub(1),
                                _ => previous.unwrap_or(0),
                            };
                            self.highlight = enabled.get(position).copied();
                            if enter {
                                choose = self.highlight.map(|i| (i, None));
                            }
                        }
                        let mut last = "";
                        let current = self.deck.current();
                        ScrollArea::vertical()
                            .id_salt(("model-list", &self.deck.active))
                            .max_height(height - 60.)
                            .show(ui, |ui| {
                                for &(idx, choice) in &matches {
                                    if last != choice.provider {
                                        ui.add_space(4.);
                                        ui.label(
                                            RichText::new(&choice.provider_name)
                                                .size(11.5)
                                                .color(MUTED),
                                        );
                                        last = &choice.provider;
                                    }
                                    let selected = current.is_some_and(|c| {
                                        c.route["provider"] == choice.provider
                                            && c.route["model"] == choice.model
                                    });
                                    let row = ui.add_enabled(
                                        choice.disabled_reason.is_none(),
                                        Button::selectable(
                                            selected,
                                            RichText::new(&choice.label).size(13.),
                                        )
                                        .min_size(vec2(ui.available_width(), 26.))
                                        .truncate(),
                                    );
                                    if row.clicked() {
                                        choose = Some((idx, None));
                                    }
                                    #[cfg(feature = "smoke")]
                                    if ui.clip_rect().contains(row.rect.center()) {
                                        self.model_rows.push((idx, row.rect));
                                    }
                                    if self.highlight == Some(idx) {
                                        ui.painter().rect_stroke(
                                            row.rect,
                                            4.,
                                            (1., GREEN),
                                            StrokeKind::Inside,
                                        );
                                        if entry.changed() || up || down {
                                            row.scroll_to_me(None);
                                        }
                                    }
                                    row.on_hover_text(
                                        choice.disabled_reason.as_deref().unwrap_or(&choice.model),
                                    );
                                    if selected && !choice.efforts.is_empty() {
                                        ui.horizontal_wrapped(|ui| {
                                            for level in &choice.efforts {
                                                if ui
                                                    .selectable_label(
                                                        current.is_some_and(|c| {
                                                            c.route["reasoning_effort"] == *level
                                                        }),
                                                        level,
                                                    )
                                                    .clicked()
                                                {
                                                    choose = Some((idx, Some(level.clone())));
                                                }
                                            }
                                        });
                                    }
                                }
                                if matches.is_empty() {
                                    ui.weak(if self.deck.catalog.is_empty() {
                                        "No configured models"
                                    } else {
                                        "No matching models"
                                    });
                                }
                            });
                    });
            });
        if let Some((index, effort)) = choose {
            let choice = self.deck.catalog[index].clone();
            let cmd = self.deck.select(&choice, effort.as_deref());
            self.post(cmd);
            self.menu = false;
        } else if area.response.clicked_elsewhere()
            && !self
                .model
                .contains(ui.input(|i| i.pointer.hover_pos()).unwrap_or_default())
        {
            self.menu = false;
        }
    }
}

fn activity(ui: &mut Ui, steps: &[Step]) {
    for step in steps {
        let name = &step.name;
        let (text, color) = match step.outcome {
            Outcome::Running => (format!("Running {name}…"), GREEN),
            Outcome::Completed => (format!("Ran {name}"), MUTED),
            Outcome::Cancelled => (format!("{name} stopped"), MUTED),
            Outcome::Failed => (format!("{name} failed"), Color32::LIGHT_RED),
            Outcome::Unknown => (format!("{name} · result unconfirmed"), MUTED),
        };
        let text = match step.duration {
            Some(ms) if ms >= 1000 => format!("{text}  ·  {:.1}s", ms as f64 / 1000.),
            Some(ms) => format!("{text}  ·  {ms}ms"),
            None => text,
        };
        let title = RichText::new(text).size(12.).color(color);
        if step.preview.is_empty() {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(14.), Sense::hover());
                symbol(ui.painter(), r.center(), Icon::Pulse, color);
                ui.add(Label::new(title).truncate());
            });
        } else {
            CollapsingHeader::new(title)
                .id_salt(("tool", &step.id))
                .show(ui, |ui| {
                    ui.add(
                        Label::new(RichText::new(&step.preview).monospace().size(12.))
                            .selectable(true)
                            .wrap(),
                    );
                });
        }
    }
    if !steps.is_empty() {
        ui.add_space(3.);
    }
}

fn bubble(ui: &mut Ui, user: bool, text: &str, w: f32) {
    if text.is_empty() {
        return;
    }
    let layout = if user {
        Layout::right_to_left(Align::TOP)
    } else {
        Layout::top_down(Align::Min)
    };
    ui.with_layout(layout, |ui| {
        let mut frame = Frame::NONE;
        if user {
            frame = frame
                .fill(Color32::from_gray(34))
                .corner_radius(10)
                .inner_margin(Margin::symmetric(13, 10));
        }
        frame.show(ui, |ui| {
            ui.set_max_width(if user { w * 0.8 - 24. } else { w });
            ui.add(
                Label::new(RichText::new(text).size(15.).color(PAPER))
                    .wrap()
                    .selectable(true)
                    .halign(Align::Min),
            );
        });
    });
    ui.add_space(18.);
}

impl eframe::App for Desktop {
    #[cfg(feature = "smoke")]
    fn raw_input_hook(&mut self, _ctx: &Context, input: &mut RawInput) {
        if let Some(smoke) = self.smoke.as_mut() {
            input.events.append(&mut smoke.input);
        }
    }
    fn logic(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.tick(ctx);
    }
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let r = ui.max_rect();
        #[cfg(target_os = "macos")]
        if self.browser.prepare(&ctx, _frame, &self.deck) {
            self.inspector = false;
            self.list_only = false;
        }
        self.keyboard(&ctx, r.width());
        let web = self.web_open();
        if !Columns::compact(r.width(), web || self.inspector) {
            self.list_only = false;
        }
        let columns = Columns::fit(r.width(), self.sidebar, self.list_only, web, self.inspector);
        let w = columns.history;
        let d = columns.detail;
        let top = Rect::from_min_size(r.min, vec2(r.width(), 36.));
        let foot = Rect::from_min_size(r.left_bottom() - vec2(0., 25.), vec2(r.width(), 25.));
        let mid = Rect::from_min_max(
            pos2(r.left() + w, top.bottom()),
            pos2(r.right() - d, foot.top()),
        );
        ui.painter().rect_filled(r, 0., INK);
        if w > 0. {
            let side = Rect::from_min_max(r.min, mid.left_bottom());
            ui.painter().rect_filled(side, 0., PANEL);
            ui.painter().vline(side.right(), side.y_range(), (1., EDGE));
            self.history(ui, Rect::from_min_max(top.left_bottom(), side.max));
        }
        self.top(ui, top);
        if d > 0. {
            let rect = Rect::from_min_max(mid.right_top(), foot.right_top());
            ui.painter().rect_filled(rect, 0., PANEL);
            ui.painter().vline(rect.left(), rect.y_range(), (1., EDGE));
            if !web {
                self.details(ui, rect);
            }
        }
        if columns.chat > 0. {
            self.conversation(ui, mid);
        } else {
            self.menu = false;
        }
        self.footer(ui, foot);
        #[cfg(target_os = "macos")]
        {
            if web && d > 0. {
                let bounds = Rect::from_min_max(mid.right_top(), foot.right_top());
                self.browser.panel(
                    ui,
                    _frame,
                    bounds,
                    &self.deck.active,
                    self.deck.title(),
                    self.settings || self.menu || self.deck.switching.is_some(),
                );
            } else {
                self.browser.hide();
            }
            for reply in self.browser.finish(&ctx) {
                self.post(Some(reply));
            }
        }
        if self.settings {
            Window::new("Settings")
                .open(&mut self.settings)
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .min_width(320.)
                .show(&ctx, |ui| {
                    ui.heading("Appearance");
                    ui.checkbox(&mut self.animate, "Animate the welcome screen");
                    ui.separator();
                    ui.heading("Desktop");
                    ui.label(self.config.runtime.label());
                    ui.weak("Native profile");
                    ui.label(self.config.data.display().to_string());
                    #[cfg(target_os = "macos")]
                    ui.weak("Each chat keeps its own tabs. Website sign-ins end at Quit.");
                    ui.separator();
                    ui.label("Enter to send    ·    Shift + Enter for a new line");
                });
        }
        #[cfg(feature = "smoke")]
        if let Some(mut smoke) = self.smoke.take() {
            smoke.tick(self, &ctx);
            self.smoke = Some(smoke);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Columns;

    #[test]
    fn panels_never_overlap_or_leave_an_unusable_chat() {
        for width in [
            480., 541., 550., 589., 590., 699., 700., 919., 920., 1250., 2560.,
        ] {
            for (web, details) in [(true, false), (false, true), (false, false)] {
                for sidebar in [true, false] {
                    for list in [true, false] {
                        let c = Columns::fit(width, sidebar, list, web, details);
                        assert!((c.history + c.chat + c.detail - width).abs() < 0.01);
                        assert!(c.chat == 0. || c.chat >= 330.);
                        if list && Columns::compact(width, web || details) {
                            assert_eq!(c.history, width);
                            assert_eq!(c.detail, 0.);
                        } else if web {
                            assert!(c.detail >= 260.);
                        } else if details {
                            assert!(c.detail >= 212.);
                        } else {
                            assert_eq!(c.detail, 0.);
                        }
                    }
                }
            }
        }
    }
}

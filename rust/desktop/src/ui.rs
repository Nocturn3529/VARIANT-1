mod accounts;
mod automations;
#[cfg(target_os = "macos")]
mod browser_settings;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod changes;
mod computer;
mod console;
mod continuity;
mod engine;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod files;
mod local_models;
mod mcp;
mod picker;
mod recipes;
mod review;
mod settings;
mod sidebar;
#[cfg(target_os = "macos")]
mod speech;
mod tools;
mod turns;
use crate::{
    art::*,
    deck::{Deck, Outcome, Step, turns::Pause},
    host::{Config, Runtime},
    transport::{Event as Wire, Link},
    widgets::*,
};
use eframe::egui::*;
use serde_json::Value;
use std::time::Duration;

fn token_count(n: u64) -> String {
    let mut text = n.to_string();
    for i in (1..text.len()).rev().skip(2).step_by(3) {
        text.insert(i, ',');
    }
    text
}

fn notice_text(p: &Painter, text: &str, width: f32) -> std::sync::Arc<Galley> {
    let mut job = text::LayoutJob::simple(
        text.into(),
        FontId::proportional(12.),
        PAPER,
        (width - 90.).max(1.),
    );
    job.wrap.max_rows = 4;
    p.layout_job(job)
}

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
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub(super) files: crate::workbench::Files,
    inspector: bool,
    inspector_tab: turns::Tab,
    #[cfg(target_os = "macos")]
    pub browser: crate::browser::Browser,
    pub menu: bool,
    pub(crate) settings: settings::Settings,
    pub(crate) accounts: Option<crate::accounts::Accounts>,
    pub(super) models: picker::Picker,
    pub(super) manager: sidebar::Manager,
    pub(super) tasks: crate::automations::Automations,
    pub(super) reviews: crate::review::Reviews,
    pub(super) computer: crate::review::ComputerReviews,
    pub(super) console: crate::console::Console,
    pub(super) continuity: crate::continuity::Continuity,
    pub(super) tools: crate::tool_catalog::Tools,
    #[cfg(target_os = "macos")]
    pub(super) speech: crate::speech::Speech,
    review_view: review::View,
    animate: bool,
    focus_search: bool,
    pub composer: Rect,
    pub send: Rect,
    pub model: Rect,
    #[cfg(feature = "smoke")]
    smoke: Option<crate::smoke::Smoke>,
}

fn desktop_style(ctx: &Context) {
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
}

impl Desktop {
    pub fn new(ctx: &Context, config: Config) -> Self {
        desktop_style(ctx);
        Self {
            deck: Deck::default(),
            link: Some(Link::launch(config.clone(), ctx.clone())),
            #[cfg(target_os = "macos")]
            browser: crate::browser::Browser::new(&config.data),
            models: picker::Picker::load(&config.data),
            config,
            failure: None,
            sidebar: true,
            list_only: false,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            files: Default::default(),
            inspector: false,
            inspector_tab: turns::Tab::default(),
            menu: false,
            settings: settings::Settings::default(),
            accounts: None,
            manager: sidebar::Manager::default(),
            tasks: crate::automations::Automations::default(),
            reviews: Default::default(),
            computer: Default::default(),
            console: Default::default(),
            continuity: Default::default(),
            tools: Default::default(),
            #[cfg(target_os = "macos")]
            speech: Default::default(),
            review_view: Default::default(),
            animate: true,
            focus_search: false,
            logo: logo(ctx),
            composer: Rect::NOTHING,
            send: Rect::NOTHING,
            model: Rect::NOTHING,
            #[cfg(feature = "smoke")]
            smoke: crate::smoke::Smoke::load(),
        }
    }

    pub fn post(&mut self, cmd: Option<Value>) {
        let Some(value) = cmd else {
            return;
        };
        #[cfg(feature = "smoke")]
        if matches!(
            value["type"].as_str(),
            Some("inference:install" | "inference:install:cancel")
        ) {
            assert_ne!(std::env::var("VARIANT1_NATIVE_SMOKE").as_deref(), Ok("1"));
        }
        #[cfg(feature = "smoke")]
        let value = if value["type"] == "terminal:open"
            && std::env::var("VARIANT1_NATIVE_TERMINAL").as_deref() == Ok("1")
        {
            self.smoke
                .as_ref()
                .expect("Isolated terminal test required")
                .terminal_command(value)
        } else {
            value
        };
        if matches!(
            value["type"].as_str(),
            Some(
                "mcp-v2:server"
                    | "kernel:continuity:set"
                    | "terminal:write"
                    | "cloud:credential:set"
            )
        ) {
            let receipt = serde_json::json!({"request_id":value["request_id"]});
            if !Link::send(self.link.as_ref(), self.deck.epoch, value)
                && !self.accounts.as_mut().is_some_and(|a| a.failed(&receipt))
                && !self.continuity.failed(&receipt)
                && !self.console.failed(&receipt)
            {
                self.settings.failed(&receipt);
            }
            return;
        }
        if Link::send(self.link.as_ref(), self.deck.epoch, value.clone()) {
            #[cfg(target_os = "macos")]
            self.speech.posted(&self.deck, &value);
            return;
        }
        #[cfg(target_os = "macos")]
        if self.speech.failed(&value) || self.browser.preferences.failed(&value) {
            return;
        }
        if self.accounts.as_mut().is_some_and(|a| a.failed(&value))
            || crate::accounts::intercept(&value)
        {
            return;
        }
        if !self.console.failed(&value)
            && !self.continuity.failed(&value)
            && !self.tools.failed(&value)
            && !self.settings.failed(&value)
            && !self.tasks.failed(&value)
            && !self.reviews.failed(&mut self.deck, &value)
            && !self.computer.failed(&mut self.deck, &value)
        {
            self.deck.failed_send(&value)
        }
    }
    pub fn change(&mut self, id: Option<&str>) {
        let cmd = self.deck.navigate(id);
        self.post(cmd);
        self.menu = false;
        self.list_only = false;
    }
    fn browser_waiting(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.browser.preferences.prompt().is_some()
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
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
    fn files_open(&self) -> bool {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            self.files.open
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            false
        }
    }
    fn toggle_list(&mut self, width: f32, search: bool) {
        if Columns::compact(
            width,
            self.web_open() || self.files_open() || self.console.open || self.inspector,
        ) {
            self.list_only = search || !self.list_only;
        } else {
            self.sidebar = search || !self.sidebar;
        }
        self.menu = false;
        self.focus_search = search;
    }
    fn tick(&mut self, ctx: &Context) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        self.poll_files(ctx);
        for _ in 0..256 {
            let Some(event) = self.link.as_ref().and_then(|l| l.events.try_recv().ok()) else {
                break;
            };
            match event {
                Wire::Online(epoch, origin) => {
                    self.deck.bind_origin(&origin);
                    let cmd = self.deck.online(epoch);
                    self.post(Some(cmd));
                    if self.config.runtime == Runtime::Native {
                        #[cfg(target_os = "macos")]
                        {
                            let command = self.speech.connect(epoch, std::time::Instant::now());
                            self.post(Some(command));
                        }
                        let register = self.reviews.register(&mut self.deck);
                        self.post(Some(register));
                        let register = self.computer.register(&mut self.deck);
                        self.post(Some(register));
                    }
                    #[cfg(target_os = "macos")]
                    {
                        let register = self
                            .browser
                            .register(self.config.runtime == Runtime::Native);
                        self.post(Some(register));
                    }
                }
                Wire::Account(reply) => {
                    if let Some(a) = &mut self.accounts {
                        let command = a.receive(reply, std::time::Instant::now());
                        if a.take_model_refresh() && self.deck.ready() {
                            let options = self.deck.refresh_models();
                            self.post(Some(options));
                        }
                        self.post(command);
                    }
                }
                Wire::Frame(mut value) => {
                    if matches!(
                        value["type"].as_str(),
                        Some(
                            "local-models:result"
                                | "inference:recipes"
                                | "inference:recipe:saved"
                                | "inference:recipe:removed"
                                | "inference:recipe:cancelled"
                                | "inference:runtime:process"
                        )
                    ) && let Some(panel) = self.settings.recipes.as_mut()
                    {
                        let cmd = panel.receive(&value, std::time::Instant::now());
                        self.post(cmd);
                        continue;
                    }
                    if value["type"] == "local-models:result" {
                        let refresh = self
                            .settings
                            .local
                            .as_mut()
                            .and_then(|p| p.receive(&value, std::time::Instant::now()));
                        if refresh.is_some() && self.deck.ready() {
                            let options = self.deck.refresh_models();
                            self.post(Some(options));
                        }
                        self.post(refresh);
                        continue;
                    }
                    if self
                        .console
                        .receive(&self.deck, &value, std::time::Instant::now())
                    {
                        continue;
                    }
                    if value["type"] == "kernel:accepted"
                        || value["type"] == "kernel:rejected"
                        || value["type"] == "chat:runtime"
                    {
                        let handled =
                            self.continuity
                                .receive(&self.deck, &value, std::time::Instant::now());
                        if let Some(Value::String(token)) =
                            value.pointer_mut("/result/policy/recovery/proof")
                        {
                            zeroize::Zeroize::zeroize(token);
                        }
                        if handled {
                            continue;
                        }
                    }
                    #[cfg(target_os = "macos")]
                    if self.config.runtime == Runtime::Native {
                        if matches!(
                            value["type"].as_str(),
                            Some(
                                "browser:state"
                                    | "browser:settings"
                                    | "browser:selection:result"
                                    | "browser:resolve:result"
                                    | "browser:recordings"
                            )
                        ) {
                            let command = self.browser.preferences.receive(
                                &self.deck,
                                &value,
                                std::time::Instant::now(),
                            );
                            self.post(command);
                            continue;
                        }
                        if value["type"] == "error" && self.browser.preferences.failed(&value) {
                            continue;
                        }
                        let command =
                            self.speech
                                .receive(&self.deck, &value, std::time::Instant::now());
                        self.post(command);
                        if matches!(
                            value["type"].as_str(),
                            Some(
                                "speak"
                                    | "engine"
                                    | "config"
                                    | "speech:accepted"
                                    | "speech:rejected"
                            )
                        ) {
                            continue;
                        }
                    }
                    if value["operation"] == "mcp.server" {
                        if let Some(panel) = &mut self.settings.mcp {
                            panel.receive(&self.deck, &value, std::time::Instant::now());
                        }
                        continue;
                    }
                    if value["type"] == "error"
                        && (self.computer.failed(&mut self.deck, &value)
                            || self.reviews.failed(&mut self.deck, &value))
                    {
                        continue;
                    }
                    let channel = value["type"]
                        .as_str()
                        .and_then(|s| s.split_once(":review:"))
                        .map(|(kind, _)| kind);
                    if let Some(kind @ ("patch" | "desktop")) = channel {
                        let now = std::time::Instant::now();
                        let cmd = if kind == "desktop" {
                            let reply = self.computer.receive(&mut self.deck, value, now);
                            if self.reviews.waiting() && self.computer.pending.is_some() {
                                self.computer.decide(&self.deck, false, now)
                            } else {
                                reply
                            }
                        } else {
                            let reply = self.reviews.receive(&mut self.deck, value, now);
                            if self.computer.waiting() && self.reviews.pending.is_some() {
                                self.reviews.decide(&self.deck, false, now)
                            } else {
                                reply
                            }
                        };
                        self.post(cmd);
                        continue;
                    }
                    if self
                        .tools
                        .receive(&self.deck, &value, std::time::Instant::now())
                        || self.settings.receive(&value)
                    {
                        continue;
                    }
                    if matches!(
                        value["type"].as_str(),
                        Some(
                            "automations"
                                | "automations:history"
                                | "automation:accepted"
                                | "automation:error"
                        )
                    ) {
                        self.tasks.receive(&value);
                        continue;
                    }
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
                    if let Some(key) = self.deck.applied.take() {
                        self.models.remember(&self.config.data, key);
                    }
                    if refresh {
                        let request = self.deck.inventory();
                        self.post(request);
                    }
                }
                Wire::Offline => {
                    self.reviews.disconnect(&mut self.deck);
                    self.computer.disconnect(&mut self.deck);
                    self.settings.disconnect();
                    self.accounts = None;
                    self.tasks.offline();
                    #[cfg(target_os = "macos")]
                    self.browser.disconnect();
                    self.deck.offline();
                    self.menu = false
                }
                Wire::Failed(reason) => {
                    self.reviews.disconnect(&mut self.deck);
                    self.computer.disconnect(&mut self.deck);
                    self.settings.disconnect();
                    self.accounts = None;
                    self.tasks.offline();
                    #[cfg(target_os = "macos")]
                    self.browser.disconnect();
                    self.failure = Some(reason);
                    self.deck.offline();
                    self.menu = false
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            let browser = &mut self.browser.preferences;
            browser.sync(&self.deck, std::time::Instant::now());
            if let Some(message) = browser.notice.take() {
                self.deck.notice = message.into();
            }
            if browser.prompt().is_some() || browser.busy() {
                ctx.request_repaint_after(Duration::from_millis(300));
            }
            self.speech.tick(&self.deck, std::time::Instant::now());
            if self.speech.can_stop() || self.speech.busy() {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }
        if self
            .settings
            .mcp
            .as_mut()
            .is_some_and(|m| !m.tick(&self.deck, std::time::Instant::now()))
        {
            self.settings.mcp = None;
        }
        self.tick_tools(ctx);
        self.tick_continuity(ctx);
        self.tick_console(ctx);
        if self.computer.waiting() {
            let cmd = self
                .computer
                .tick(&mut self.deck, std::time::Instant::now());
            self.post(cmd);
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        if self.reviews.waiting() {
            let cmd = self.reviews.tick(&mut self.deck, std::time::Instant::now());
            self.post(cmd);
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        let cmd = self.tasks.tick(self.deck.epoch > 0);
        self.post(cmd);
        if self.tasks.busy() {
            ctx.request_repaint_after(Duration::from_millis(400));
        }
        let cmd = self.deck.library.tick(self.deck.epoch > 0);
        self.post(cmd);
        if self.deck.library.searching()
            || self.deck.library.edit.as_ref().is_some_and(|e| e.busy())
        {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
        if self.deck.switching.is_some()
            || self.deck.setting.is_some()
            || self.deck.questions.waiting()
            || self
                .deck
                .chats
                .values()
                .any(|chat| chat.mutation.waiting() || chat.controls_waiting())
        {
            let command = self.deck.expire(self.config.runtime == Runtime::Native);
            self.post(command);
            ctx.request_repaint_after(Duration::from_millis(400));
        }
    }
    fn keyboard(&mut self, ctx: &Context, width: f32) {
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Q)) {
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            if self.confirm_quit() {
                return;
            }
            ctx.send_viewport_cmd(ViewportCommand::Close)
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if self.files.quitting {
            return;
        }
        if self.computer.pending.is_some()
            || self.reviews.pending.is_some()
            || self.deck.library.edit.is_some()
            || self.tasks.open
        {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Comma)) {
            self.settings.toggle();
            self.menu = false;
            return;
        }
        if self.settings.open {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::N)) {
            self.change(None)
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::K)) {
            self.toggle_list(width, true)
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::B)) {
            self.toggle_list(width, false)
        }

        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            if self.menu {
                self.menu = self.models.back()
            } else if self.console.confirming() {
                self.console.cancel();
            } else if self.continuity.reviewing().is_some() {
                self.continuity.cancel();
            } else if self.tools.confirming() {
                self.tools.cancel();
            } else if !self.deck.library.query.is_empty() {
                self.deck.library.query.clear()
            } else if self.list_only {
                self.list_only = false
            } else if self.console.open {
                self.console.open = false;
            } else if self.files_open() {
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                {
                    self.files.open = false;
                }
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
            if Columns::compact(
                r.width(),
                self.web_open() || self.files_open() || self.console.open || self.inspector,
            ) {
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
            self.toggle_details();
        }
        if tool(ui, "Search conversations", button(2.), Icon::Search, false).clicked() {
            self.toggle_list(r.width(), true)
        }
        let right = |i: f32| {
            Rect::from_center_size(r.right_center() - vec2(22. + i * 34., 0.), vec2(29., 26.))
        };
        let preferences = tool(ui, "Settings", right(0.), Icon::Gear, self.settings.open);
        self.manager.watch("Settings", &preferences);
        if preferences.clicked() {
            self.settings.toggle();
            self.menu = false;
        }
        if tool(ui, "New chat", right(1.), Icon::Plus, false).clicked() {
            self.change(None)
        }
        if self.config.runtime == Runtime::Native {
            let position = if cfg!(target_os = "macos") { 4. } else { 2. };
            let terminal = tool(
                ui,
                "Terminal",
                right(position),
                Icon::Terminal,
                self.console.open,
            );
            self.manager.watch("Terminal", &terminal);
            if terminal.clicked() {
                self.console.open = !self.console.open;
                self.list_only = false;
                self.menu = false;
                if self.console.open {
                    self.inspector = false;
                    #[cfg(any(target_os = "macos", target_os = "linux"))]
                    {
                        self.files.open = false;
                    }
                    #[cfg(target_os = "macos")]
                    {
                        self.browser.open = false;
                    }
                }
            }
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let files = tool(
                ui,
                "Project files",
                right(3.),
                Icon::Folder,
                self.files.open && !self.files.changes.open,
            );
            self.manager.watch("Project files", &files);
            let changes = tool(
                ui,
                "Review changes",
                right(if cfg!(target_os = "macos") { 5. } else { 4. }),
                Icon::Changes,
                self.files.open && self.files.changes.open,
            );
            self.manager.watch("Review changes", &changes);
            if files.clicked() || changes.clicked() {
                let review = changes.clicked();
                self.files.open = !self.files.open || self.files.changes.open != review;
                self.files.changes.open = self.files.open && review;
                if self.files.changes.open
                    && let Some(owner) = self.changes_owner()
                {
                    self.files.changes.request(&owner, self.deck.epoch, None);
                }
                self.list_only = false;
                self.menu = false;
                if self.files.open {
                    self.console.open = false;
                    self.inspector = false;
                    #[cfg(target_os = "macos")]
                    {
                        self.browser.open = false;
                    }
                }
            }
        }
        #[cfg(target_os = "macos")]
        if tool(ui, "Browser", right(2.), Icon::Globe, self.browser.open).clicked() {
            self.browser.open = !self.browser.open;
            self.list_only = false;
            self.menu = false;
            if self.browser.open {
                self.console.open = false;
                self.files.open = false;
                self.inspector = false;
            }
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
        let status = match self.deck.current().filter(|c| c.pending.is_some()) {
            None if self.deck.setting.as_ref().is_some_and(|s| s.future) => "Saving default…",
            None if self.deck.setting.is_some() => "Switching model…",
            None => "Ready",
            Some(c) if c.pending.as_ref().is_some_and(|t| t.stopping) => "Stopping",
            Some(_) if self.browser_waiting() => "Waiting",
            Some(c) => match c.controls.pause {
                Pause::Paused => "Paused",
                Pause::Pausing => "Pausing",
                Pause::Running => "Working",
            },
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
        #[cfg(target_os = "macos")]
        self.speech_stop(ui, r);
        let wide = r.width() >= 505.;
        #[cfg(target_os = "macos")]
        let wide = wide && (!self.speech.can_stop() || r.width() >= 570.);
        if wide {
            p.text(
                r.right_center() - vec2(12., 0.),
                Align2::RIGHT_CENTER,
                "VARIANT-1    /    Native",
                FontId::proportional(11.),
                MUTED,
            );
        }
        if let Some(chat) = self.deck.current()
            && chat.mutation.visible()
        {
            let state = &chat.mutation;
            let enabled = self.deck.can_toggle_mutation();
            let right = r.right() - if wide { 143. } else { 7. };
            let toggle = Rect::from_min_max(
                pos2(right - 143., r.top() + 1.),
                pos2(right, r.bottom() - 1.),
            );
            let label = state.label();
            let hit = ui
                .interact(
                    toggle,
                    Id::unique(("mutation", &self.deck.active)),
                    if enabled {
                        Sense::click()
                    } else {
                        Sense::hover()
                    },
                )
                .on_hover_text(state.hint(chat.pending.is_some()));
            hit.widget_info(|| {
                WidgetInfo::selected(Role::Switch, enabled, state.enabled(), "Mutation")
            });
            let color = if !enabled {
                MUTED
            } else if state.enabled() {
                GREEN
            } else {
                PAPER
            };
            if enabled && (hit.hovered() || hit.has_focus()) {
                p.rect_filled(toggle, 5., Color32::from_gray(32));
            }
            let text = p.text(
                toggle.right_center() - vec2(7., 0.),
                Align2::RIGHT_CENTER,
                label,
                FontId::proportional(11.5),
                color,
            );
            let track = Rect::from_center_size(text.left_center() - vec2(18., 0.), vec2(22., 12.));
            p.rect_filled(
                track,
                6.,
                if state.enabled() && enabled {
                    GREEN
                } else {
                    Color32::from_gray(64)
                },
            );
            p.circle_filled(
                track.center() + vec2(if state.enabled() { 5. } else { -5. }, 0.),
                4.,
                if state.enabled() && enabled {
                    INK
                } else {
                    PAPER
                },
            );
            if enabled {
                self.manager.watch("Mutation", &hit);
                if hit.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                    let cmd = self.deck.toggle_mutation();
                    self.post(cmd);
                }
            }
        }
    }

    fn toggle_details(&mut self) {
        self.inspector_tab = turns::Tab::Details;
        self.inspector = !self.inspector;
        self.list_only = false;
        self.menu = false;
        if self.inspector {
            self.console.open = false;
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            {
                self.files.open = false;
            }
            #[cfg(target_os = "macos")]
            {
                self.browser.open = false;
            }
            let request = self.deck.inventory();
            self.post(request);
        }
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
        self.detail_tabs(&mut detail);
        ScrollArea::vertical()
            .id_salt((
                "session-details",
                &self.deck.active,
                self.inspector_tab as u8,
            ))
            .auto_shrink([false, false])
            .show(&mut detail, |ui| {
                ui.push_id(
                    (&self.deck.active.clone(), self.inspector_tab as u8),
                    |ui| {
                        if self.inspector_tab == turns::Tab::Details {
                            self.session_details(ui)
                        } else {
                            self.turn_panel(ui)
                        }
                    },
                );
            });
    }

    fn session_details(&mut self, detail: &mut Ui) {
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
            let usage = &chat.usage;
            detail.weak(if usage.previous {
                "Last known input"
            } else {
                "Latest request input"
            });
            if let Some(input) = &usage.latest {
                let estimate = if input.estimated { "Estimated · " } else { "" };
                if let (Some(limit), Some(fraction), Some(remaining)) =
                    (input.limit, input.fraction(), input.remaining())
                {
                    detail.label(format!(
                        "{estimate}{} of {} tokens",
                        token_count(input.tokens),
                        token_count(limit)
                    ));
                    detail.add(ProgressBar::new(fraction).fill(GREEN).desired_height(4.));
                    detail.weak(format!("{} tokens remaining", token_count(remaining)));
                } else {
                    detail.label(format!(
                        "{estimate}{} input tokens",
                        token_count(input.tokens)
                    ));
                }
                if let Some(cached) = input.cached {
                    detail.weak(format!("{} cached input tokens", token_count(cached)));
                }
                detail.weak("Each model request can include different tool results. Usage can drop between turns.");
            } else {
                detail.label("No input usage reported yet.");
            }
            if let Some(projected) = usage.projection {
                detail.add_space(6.);
                detail.weak("Estimated next request");
                detail.label(format!("{} tokens", token_count(projected)));
            }
            if chat.mutation.visible() {
                detail.add_space(14.);
                detail.strong(chat.mutation.label());
                detail.weak(chat.mutation.hint(chat.pending.is_some()));
            }
            detail.add_space(14.);
            detail.weak("Session");
            detail.label(format!("{} messages", chat.lines.len()));
            if let Some((pid, generation)) = self.deck.workers.get(&self.deck.active) {
                detail.label(format!("Python process {pid} · generation {generation}"));
            } else if let Some(generation) = chat.generation {
                detail.label(format!("Python kernel · generation {generation}"));
            }
            if detail
                .add_enabled(
                    self.deck.ready() && !chat.mutation.waiting(),
                    Button::new("Refresh details").small(),
                )
                .clicked()
            {
                let request = self.deck.inventory();
                self.post(request);
                for cmd in self.deck.refresh_runtime() {
                    self.post(Some(cmd));
                }
                for cmd in self.deck.refresh_control_state() {
                    self.post(Some(cmd));
                }
            }
        }
    }

    fn conversation(&mut self, ui: &mut Ui, r: Rect) {
        let rect = r.shrink2(vec2(16., 0.));
        let w = rect.width().min(760.);
        let box_rect = Rect::from_center_size(rect.center_bottom() - vec2(0., 68.), vec2(w, 108.));
        let active = self.deck.active.clone();
        let mut top = box_rect.top() - 10.;
        #[cfg(target_os = "macos")]
        {
            top = self.browser_choice(ui, box_rect, top);
        }
        let notice = self
            .failure
            .as_deref()
            .or_else(|| (!self.deck.notice.is_empty()).then_some(self.deck.notice.as_str()))
            .or_else(|| {
                self.deck
                    .current()
                    .and_then(|c| (!c.notice.is_empty()).then_some(c.notice.as_str()))
            })
            .or_else(|| {
                self.deck
                    .current()
                    .and_then(|c| (!c.mutation.notice.is_empty()).then_some(c.mutation.notice))
            })
            .or_else(|| {
                self.deck
                    .current()
                    .and_then(|c| (!c.controls.error.is_empty()).then_some(c.controls.error))
            })
            .or_else(|| (self.deck.epoch == 0).then_some("Connecting to the local host…"));
        if let Some(text) = notice {
            let copy = notice_text(ui.painter(), text, w);
            let height = (copy.size().y + 14.).max(31.);
            let line =
                Rect::from_min_size(pos2(box_rect.left(), top + 3. - height), vec2(w, height));
            ui.painter().rect_filled(line, 5., Color32::from_gray(26));
            let message = Rect::from_min_max(line.min + vec2(10., 0.), line.max - vec2(80., 0.));
            if copy.elided {
                ui.interact(message, Id::unique("composer notice"), Sense::hover())
                    .on_hover_text(text);
            }
            ui.painter().galley(
                message.left_center() - vec2(0., copy.size().y * 0.5),
                copy,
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
                        c.mutation.notice = "";
                        c.controls.error = "";
                    }
                }
            }
        }
        top = self.turn_strip(ui, box_rect, top);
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
        let browser_waiting = self.browser_waiting();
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
                                activity(ui, &line.steps, &mut self.manager);
                                bubble(ui, line.user, &line.text, width);
                            }
                            if let Some(turn) = &chat.pending {
                                bubble(ui, true, turn.display_text(), width);
                                activity(ui, &turn.steps, &mut self.manager);
                                bubble(ui, false, &turn.reply, width);
                                ui.horizontal(|ui| {
                                    if browser_waiting && !turn.stopping {
                                        ui.weak("Waiting for your browser choice…");
                                        return;
                                    }
                                    if turn.stopping || chat.controls.pause != Pause::Paused {
                                        ui.add(Spinner::new().size(12.).color(GREEN));
                                    }
                                    ui.weak(if turn.stopping {
                                        "Stopping…"
                                    } else if chat.controls.pause == Pause::Paused {
                                        "Paused"
                                    } else if chat.controls.pause == Pause::Pausing {
                                        "Pausing after the current step…"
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
                .is_some_and(|c| c.controls_idle() && !c.draft.trim().is_empty());
        let enter = engaged
            && self.reviews.pending.is_none()
            && self.computer.pending.is_none()
            && !self.tasks.open
            && self.deck.library.edit.is_none()
            && !self.menu
            && !self.settings.open
            && (!waiting
                || self.deck.current().is_some_and(|c| {
                    c.controls.ready()
                        && c.pending
                            .as_ref()
                            .is_some_and(|t| !t.stopping && !t.admission.is_empty())
                }))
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
                            .hint_text(if waiting && chat.controls.synced {
                                "Steer with Enter, or choose Follow up…"
                            } else {
                                "Ask VARIANT-1 anything…"
                            })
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
        picker::fit_model(
            &p,
            Rect::from_min_max(
                self.model.min + vec2(32., 0.),
                self.model.max - vec2(23., 0.),
            ),
            &label_text,
            self.deck
                .current()
                .and_then(|c| c.route["provider"].as_str()),
            12.5,
            PAPER,
        );
        if hit.hovered()
            && let Some(chat) = self.deck.current()
            && let (Some(provider), Some(model)) = (
                chat.route["provider"].as_str(),
                chat.route["model"].as_str(),
            )
        {
            hit.clone().on_hover_text(format!("{provider} · {model}"));
        }
        if hit.clicked() && ready && !waiting {
            self.menu = !self.menu;
            self.models.open();
        }
        self.send =
            Rect::from_center_size(box_rect.right_bottom() - vec2(29., 28.), vec2(35., 35.));
        let goal_button = self.deck.supports_turn_controls()
            && !waiting
            && self.send.left() - self.model.right() > 156.;
        if goal_button {
            let rect =
                Rect::from_center_size(self.send.left_center() - vec2(36., 0.), vec2(54., 27.));
            let hit = ui
                .put(rect, Button::new("Goal").frame(false))
                .on_hover_text("Manage this chat’s goal");
            self.manager.watch("Goal", &hit);
            if hit.clicked() {
                self.open_tab(turns::Tab::Goal)
            }
        }
        if self.send.left() - self.model.right() > 90. {
            let usage =
                Rect::from_center_size(self.model.right_center() + vec2(46., 0.), vec2(86., 28.));
            let snapshot = self.deck.current().map(|c| &c.usage);
            let latest = snapshot.and_then(|u| u.latest.as_ref());
            let fraction = latest.and_then(|u| u.fraction());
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
            let meter = ui
                .interact(usage, Id::unique("usage"), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_ui(|ui| {
                    if let Some(input) = latest {
                        let label = if snapshot.is_some_and(|s| s.previous) {
                            "Last known input"
                        } else {
                            "Latest request input"
                        };
                        let estimate = if input.estimated { "estimated " } else { "" };
                        ui.label(format!(
                            "{label} · {} {estimate}tokens",
                            token_count(input.tokens)
                        ));
                        ui.weak("Each request can use a different amount.");
                    } else {
                        ui.label("View conversation details");
                    }
                });
            self.manager.watch("Context", &meter);
            if meter.clicked() {
                if self.inspector && self.inspector_tab != turns::Tab::Details {
                    self.inspector_tab = turns::Tab::Details;
                } else {
                    self.toggle_details();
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
        } else if waiting && enter {
            let cmd = self.deck.turn_action(crate::deck::turns::Action::Steer);
            self.post(cmd);
            ui.memory_mut(|m| m.request_focus(focus));
        } else if enter || hit.clicked() && send_enabled {
            let cmd = self.deck.submit();
            self.post(cmd);
            ui.memory_mut(|m| m.request_focus(focus));
        }
        if self.menu {
            self.picker(ui);
        }
    }
}

fn activity(ui: &mut Ui, steps: &[Step], manager: &mut sidebar::Manager) {
    let mut visible = false;
    for item in steps {
        let step = match item {
            Step::Tool(step) => step,
            Step::Summary(summary) => {
                if summary.text.is_empty() {
                    continue;
                }
                visible = true;
                let (label, color) = if summary.running {
                    ("Reasoning summary · updating", GREEN)
                } else {
                    ("Reasoning summary", MUTED)
                };
                let header = CollapsingHeader::new(RichText::new(label).size(12.).color(color))
                    .id_salt(("provider_summary", &summary.id))
                    .show(ui, |ui| {
                        ui.add(
                            Label::new(RichText::new(&summary.text).size(13.).color(PAPER))
                                .wrap()
                                .selectable(true),
                        );
                    });
                manager.watch("Reasoning summary", &header.header_response);
                if header.fully_open() {
                    manager.watch("Expanded summary", &header.header_response);
                }
                continue;
            }
        };
        visible = true;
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
    if visible {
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
        #[cfg(feature = "smoke")]
        self.manager.targets.clear();
        let r = ui.max_rect();
        #[cfg(target_os = "macos")]
        if self.browser.prepare(&ctx, _frame, &self.deck) {
            self.console.open = false;
            self.files.open = false;
            self.inspector = false;
            self.list_only = false;
        }
        self.keyboard(&ctx, r.width());
        let reviewing = self.reviews.pending.is_some() || self.computer.pending.is_some();
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let quitting = self.files.quitting;
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let quitting = false;
        if reviewing || quitting {
            self.menu = false;
            ui.disable();
        }
        let web = self.web_open();
        let files = self.files_open();
        let console = self.console.open;
        if !Columns::compact(r.width(), web || files || console || self.inspector) {
            self.list_only = false;
        }
        let columns = Columns::fit(
            r.width(),
            self.sidebar,
            self.list_only,
            web || files || console,
            self.inspector,
        );
        let columns = if columns.chat == 0. && !self.list_only && self.browser_waiting() {
            Columns::fit(r.width(), self.sidebar, false, false, false)
        } else {
            columns
        };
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
            if files {
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                self.files_panel(ui, rect);
            } else if console {
                self.console_panel(ui, rect);
            } else if !web {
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
                    reviewing
                        || quitting
                        || self.settings.open
                        || self.tasks.open
                        || self.menu
                        || self.deck.switching.is_some()
                        || self.deck.library.edit.is_some(),
                );
            } else {
                self.browser.hide();
            }
            for reply in self.browser.finish(&ctx) {
                self.post(Some(reply));
            }
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if quitting && !reviewing {
            self.quit_with_drafts(&ctx);
        }
        if !reviewing && !quitting {
            self.manage_chat(&ctx);
            self.automations(&ctx);
            self.preferences(&ctx);
        }
        self.sync_accounts(&ctx, !reviewing && !quitting);
        self.review_patch(&ctx);
        self.review_computer(&ctx);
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
    fn notices_wrap_without_covering_the_dismiss_button() {
        let ctx = super::Context::default();
        let mut output = ctx.run_ui(Default::default(), |ui| {
            for width in [300., 480., 760.] {
                let action = super::notice_text(ui.painter(), "This conversation could not be safely shortened for the selected model. Keep the current model or choose one with a larger context window.", width);
                assert!(!action.elided);
                assert!(action.size().x <= width - 90. + 1.);
                let long = super::notice_text(ui.painter(), &"A long message. ".repeat(160), width);
                assert!(long.elided && long.rows.len() <= 4);
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn token_counts_are_grouped_from_the_right() {
        assert_eq!(super::token_count(0), "0");
        assert_eq!(super::token_count(999), "999");
        assert_eq!(super::token_count(1_000), "1,000");
        assert_eq!(super::token_count(62_368), "62,368");
        assert_eq!(super::token_count(1_048_576), "1,048,576");
    }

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

pub(super) mod about;
mod diagnostics;
mod external;
mod messaging;
mod navigation;
mod peers;
mod plugins;
mod receipts;
pub(super) use receipts::Receipts;
mod routing;
mod server;
mod service_keys;
mod setup;
mod usage;
mod web_search;
use super::*;
use navigation::Page;
use serde_json::json;
use std::time::Instant;
use uuid::Uuid;

#[derive(Default)]
pub(crate) struct Settings {
    pub open: bool,
    about: about::About,
    #[cfg(target_os = "macos")]
    login: crate::login::Preferences,
    live_logs: bool,
    control: Option<Control>,
    diagnostics: Option<Box<diagnostics::Panel>>,
    external: Option<Box<external::Panel>>,
    usage: Option<Box<usage::Panel>>,
    search: Option<Box<web_search::Panel>>,
    service_keys: Option<Box<service_keys::Panel>>,
    routing: Option<Box<routing::Panel>>,
    plugins: Option<Box<plugins::Panel>>,
    guide: bool,
    browser: bool,
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    managed: Option<Box<crate::managed_browser::Panel>>,
    pub(super) accounts: bool,
    pub(crate) local: Option<crate::local_models::Library>,
    pub(crate) recipes: Option<crate::recipes::Panel>,
    pub(crate) voice: Option<Box<crate::voice::Panel>>,
    pub(super) mcp: Option<mcp::Panel>,
    pub(crate) server: bool,
    pub(crate) messaging: Option<Box<crate::messaging::Panel>>,
    pub(crate) peers: Option<Box<crate::peers::Panel>>,
}

#[derive(Default)]
struct Control {
    report: Option<Report>,
    pending: Option<(String, Instant)>,
    poll: Option<Instant>,
    confirm: bool,
    error: Option<&'static str>,
}

#[derive(PartialEq, Eq)]
enum Driver {
    Unavailable,
    Stopped,
    Running,
    Waiting,
    Error,
}

struct Report {
    driver: Driver,
    version: String,
    disabled: bool,
    mac: bool,
    access: Option<bool>,
    recording: Option<bool>,
    can_request: bool,
    linux: Option<&'static str>,
}

impl Report {
    fn parse(value: &Value) -> Option<Self> {
        if value["ok"] != true {
            return None;
        }
        let device = &value["driver"];
        let driver = match (device["state"].as_str()?, device["available"].as_bool()?) {
            ("unavailable", false) => Driver::Unavailable,
            ("stopped", true) => Driver::Stopped,
            ("running", true) => Driver::Running,
            ("waiting_permissions", true) => Driver::Waiting,
            ("error", true) => Driver::Error,
            _ => return None,
        };
        let version = device["version"]
            .as_str()
            .filter(|s| s.len() <= 64 && s.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
            .unwrap_or_default()
            .to_owned();
        let mac = value["platform"] == "darwin";
        let available = driver != Driver::Unavailable;
        let linux =
            (value["platform"] == "linux").then(|| match value["window_backend"].as_str() {
                Some("xwayland") => "XWayland",
                Some("wayland") => "Wayland",
                Some("x11") => "X11",
                _ => "Unavailable",
            });
        let permission = |key: &str| {
            if mac && available {
                value["permissions"][key].as_bool()
            } else {
                None
            }
        };
        Some(Self {
            disabled: !available && device["error"] == "Desktop control is disabled.",
            can_request: mac
                && available
                && driver != Driver::Waiting
                && value["can_request_permissions"] == true,
            access: permission("accessibility"),
            recording: permission("screen_recording"),
            mac,
            linux,
            driver,
            version,
        })
    }
}

impl Control {
    fn query(&mut self, now: Instant, request: bool) -> Option<Value> {
        if self.pending.is_some() || (request && !(self.confirm && self.can_ask())) {
            return None;
        }
        self.confirm = false;
        self.poll = None;
        self.error = None;
        let key = Uuid::new_v4().to_string();
        let value = if request {
            self.report = None;
            json!({"type":"desktop:permissions:request","request_id":key,"user_initiated":true})
        } else {
            json!({"type":"desktop:status","request_id":key})
        };
        self.pending = Some((key, now + Duration::from_secs(10)));
        Some(value)
    }

    fn can_ask(&self) -> bool {
        self.pending.is_none() && self.report.as_ref().is_some_and(|r| r.can_request)
    }

    fn matches(&self, value: &Value) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|(key, _)| value["request_id"] == *key)
    }

    fn fail(&mut self, message: &'static str) {
        *self = Self {
            error: Some(message),
            ..Self::default()
        };
    }

    fn receive(&mut self, value: &Value, now: Instant) {
        if !self.matches(value) {
            return;
        }
        let Some(report) = Report::parse(value) else {
            self.fail("Couldn’t read desktop status. Refresh to check again.");
            return;
        };
        self.pending = None;
        self.poll = (report.driver == Driver::Waiting).then_some(now + Duration::from_secs(1));
        self.report = Some(report);
    }

    fn tick(&mut self, now: Instant) -> Option<Value> {
        if let Some((_, expires)) = self.pending.as_ref() {
            if *expires <= now {
                self.fail("No response from the host. Refresh to check the latest status.");
            }
            return None;
        }
        if self.error.is_none() && (self.report.is_none() || self.poll.is_some_and(|at| at <= now))
        {
            return self.query(now, false);
        }
        None
    }
}

impl Settings {
    pub(super) fn permits_plugin_queue(&self, deck: &Deck, value: &Value) -> bool {
        self.open
            && self.plugins.as_ref().is_some_and(|panel| {
                panel.current(deck) && panel.permits_queue(value, Instant::now())
            })
    }

    pub(super) fn editing(&self) -> bool {
        self.external.as_ref().is_some_and(|p| p.editing_export())
            || self.messaging.as_ref().is_some_and(|p| {
                p.setup.as_ref().is_some_and(|s| s.form.is_some()) || !p.live.idle()
            })
            || self.routing.as_ref().is_some_and(|p| p.editing())
            || self.service_keys.as_ref().is_some_and(|p| p.editing())
            || self.recipes.as_ref().is_some_and(|p| p.draft.is_some())
            || self.mcp.as_ref().is_some_and(|p| p.editing())
            || self.voice.as_ref().is_some_and(|p| {
                !p.key.is_empty()
                    || p.review().is_some()
                    || p.state().is_some_and(|s| s.tts.speed != p.speed)
            })
    }

    pub(super) fn saving(&self) -> bool {
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        if self.managed.as_ref().is_some_and(|panel| panel.saving()) {
            return true;
        }
        self.external.as_ref().is_some_and(|p| p.sending_export())
            || self.plugins.as_ref().is_some_and(|p| p.saving())
            || self.search.as_ref().is_some_and(|p| p.saving())
            || self
                .messaging
                .as_ref()
                .is_some_and(|p| p.saving() || p.live.deciding())
            || self.routing.as_ref().is_some_and(|p| p.saving())
            || self.service_keys.as_ref().is_some_and(|p| p.saving())
            || self.recipes.as_ref().is_some_and(|p| p.saving())
            || self.mcp.as_ref().is_some_and(|p| p.saving())
            || self.voice.as_ref().is_some_and(|p| p.saving())
            || self.peers.as_ref().is_some_and(|p| p.saving())
            || self.local.as_ref().is_some_and(|p| p.changing())
    }

    #[cfg(all(feature = "smoke", any(target_os = "windows", target_os = "linux")))]
    pub(crate) fn managed_browser_step(&self) -> Option<&'static str> {
        self.managed
            .as_deref()
            .map(crate::managed_browser::Panel::smoke_step)
    }

    #[cfg(target_os = "macos")]
    pub(super) fn browser_open(&self) -> bool {
        self.open && self.browser
    }
    #[cfg(target_os = "macos")]
    pub(super) fn review_browser(&mut self) {
        *self = Self {
            open: true,
            browser: true,
            ..Default::default()
        };
    }

    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    fn menu_open(&mut self, logs: bool) {
        if self.page() != Page::General || self.editing() || self.saving() {
            return;
        }
        self.open = true;
        self.live_logs = logs;
    }

    pub(super) fn toggle(&mut self) {
        *self = Self {
            open: !self.open,
            ..Default::default()
        };
    }

    pub(super) fn disconnect(&mut self) {
        #[cfg(target_os = "macos")]
        {
            self.login = Default::default();
        }
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        {
            self.managed = None;
            self.browser = false;
        }
        self.external = None;
        self.usage = None;
        self.routing = None;
        self.plugins = None;
        self.search = None;
        self.service_keys = None;
        self.accounts = false;
        self.diagnostics = None;
        self.voice = None;
        self.local = None;
        self.recipes = None;
        self.mcp = None;
        self.peers = None;
        self.messaging = None;
        self.server = false;
        if let Some(c) = &mut self.control {
            *c = Control::default();
        }
    }

    pub(super) fn service_keys_changed(&mut self) {
        if let Some(panel) = self.service_keys.as_mut() {
            panel.changed();
        }
    }

    pub(super) fn receive(&mut self, value: &Value) -> bool {
        if matches!(
            value["type"].as_str(),
            Some("model:usage:summary" | "performance:summary")
        ) {
            if let Some(panel) = &mut self.usage {
                panel.receive(value, Instant::now());
            }
            return true;
        }
        if value["type"] == "external-context:result" {
            if let Some(panel) = self.external.as_mut() {
                panel.receive(value, Instant::now());
            }
            return true;
        }
        if matches!(
            value["type"].as_str(),
            Some("extension-v2:accepted" | "extension-v2:rejected")
        ) && matches!(
            value["operation"].as_str(),
            Some(
                "review"
                    | "confirm"
                    | "sources"
                    | "install-reviewed"
                    | "review-queued"
                    | "cancel-queued"
            )
        ) {
            if let Some(panel) = self.plugins.as_mut() {
                panel.receive(value, Instant::now());
            }
            return true;
        }
        if value["type"] == "provider-recovery:result" {
            if let Some(panel) = self.routing.as_mut() {
                panel.receive(value, Instant::now());
            }
            return true;
        }
        if value["type"] == "local:prewarm:result" {
            if let Some(startup) = self.local.as_mut().and_then(|p| p.startup.as_mut()) {
                startup.receive(value, Instant::now());
            }
            return true;
        }
        if value["type"] == "service-keys:result" {
            if let Some(panel) = self.service_keys.as_mut() {
                panel.receive(value, Instant::now());
            }
            return true;
        }
        if matches!(
            value["type"].as_str(),
            Some("web_search:choices" | "searxng:status")
        ) {
            if let Some(panel) = self.search.as_mut() {
                panel.receive(value, Instant::now());
            }
            return true;
        }
        if matches!(
            value["type"].as_str(),
            Some("doctor:result" | "inference:doctor")
        ) {
            if let Some(panel) = &mut self.diagnostics {
                panel.receive(value, Instant::now());
            }
            return true;
        }
        if matches!(
            value["type"].as_str(),
            Some("inference:platform" | "inference:install:job" | "inference:install:cancelled")
        ) {
            if let Some(panel) = self.local.as_mut().and_then(|p| p.engine.as_mut()) {
                panel.receive(value, Instant::now());
            }
            return true;
        }
        if value["type"] == "desktop:status" {
            if let Some(c) = &mut self.control {
                c.receive(value, Instant::now());
            }
            return true;
        }
        value["type"] == "error" && self.failed(value)
    }

    pub(super) fn failed(&mut self, value: &Value) -> bool {
        if self.voice.as_mut().is_some_and(|p| p.failed(value))
            || self.diagnostics.as_mut().is_some_and(|p| p.failed(value))
            || self.usage.as_mut().is_some_and(|p| p.failed(value))
            || self.search.as_mut().is_some_and(|p| p.failed(value))
            || self.service_keys.as_mut().is_some_and(|p| p.failed(value))
            || self.routing.as_mut().is_some_and(|p| p.failed(value))
            || self.external.as_mut().is_some_and(|p| p.failed(value))
            || self.plugins.as_mut().is_some_and(|p| p.failed(value))
            || self.local.as_mut().is_some_and(|p| p.failed(value))
            || self.recipes.as_mut().is_some_and(|p| p.failed(value))
            || self.mcp.as_mut().is_some_and(|p| p.failed(value))
            || self.messaging.as_mut().is_some_and(|p| p.failed(value))
            || self.peers.as_mut().is_some_and(|p| p.failed(value))
        {
            return true;
        }
        if let Some(c) = &mut self.control
            && c.matches(value)
        {
            c.fail("Desktop status is unavailable. Refresh to check again.");
            return true;
        }
        false
    }

    #[cfg(feature = "smoke")]
    pub(crate) fn mcp_progress(&self) -> Option<&'static str> {
        self.mcp.as_ref().map(mcp::Panel::progress)
    }

    #[cfg(feature = "smoke")]
    pub(crate) fn disabled(&self) -> bool {
        self.control.as_ref().is_some_and(|c| {
            c.pending.is_none()
                && c.report.as_ref().is_some_and(|r| {
                    r.disabled && !r.can_request && r.access.is_none() && r.recording.is_none()
                })
        })
    }
}

fn grant(ui: &mut Ui, name: &str, value: Option<bool>) {
    let (label, color) = match value {
        Some(true) => ("Allowed", GREEN),
        Some(false) => ("Not allowed", PAPER),
        None => ("Unknown", MUTED),
    };
    ui.horizontal(|ui| {
        ui.label(name);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.colored_label(color, label);
        });
    });
}

fn describe(ui: &mut Ui, info: &Report) {
    let (label, color) = match info.driver {
        Driver::Unavailable if info.disabled => ("Disabled", MUTED),
        Driver::Unavailable => ("Unavailable", MUTED),
        Driver::Running => ("Running", GREEN),
        Driver::Stopped => ("Installed", PAPER),
        Driver::Waiting => ("Waiting for permission", PAPER),
        Driver::Error => ("Check failed", Color32::LIGHT_RED),
    };
    ui.horizontal_wrapped(|ui| {
        ui.strong("CuaDriver");
        if !info.version.is_empty() {
            ui.weak(&info.version);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.colored_label(color, label);
        });
    });
    if info.driver == Driver::Unavailable {
        ui.weak(if info.disabled {
            "Desktop control is disabled for this launch."
        } else {
            "This installation has no usable desktop driver."
        });
        return;
    }
    if info.mac {
        ui.add_space(7.);
        grant(ui, "Accessibility", info.access);
        grant(ui, "Screen Recording", info.recording);
        ui.add_space(4.);
        ui.weak(match info.driver {
            Driver::Waiting => "Check the macOS prompts, then return here. Status refreshes automatically.",
            Driver::Error => "Couldn’t verify permissions. Check CuaDriver in System Settings under Privacy & Security.",
            _ => "These are the last permissions reported by CuaDriver. Refreshing status won’t start the driver.",
        });
    } else if let Some(backend) = info.linux {
        ui.label(format!("Window system · {backend}"));
    }
}

fn controls(
    ui: &mut Ui,
    c: &mut Control,
    manager: &mut sidebar::Manager,
    online: bool,
) -> Option<Value> {
    if !online {
        ui.weak("Waiting for the host to reconnect…");
        return None;
    }
    let now = Instant::now();
    let mut next = c.tick(now);
    if let Some(report) = c.report.as_ref() {
        describe(ui, report);
    } else if let Some(message) = c.error {
        ui.colored_label(Color32::LIGHT_RED, message);
    } else {
        ui.weak("Checking driver status…");
    }
    ui.add_space(8.);
    if c.confirm {
        ui.strong("Request access for CuaDriver?");
        ui.label("macOS may ask for Accessibility to interact with apps and Screen Recording to see their contents. You can change either permission in System Settings.");
        ui.add_space(5.);
        ui.horizontal_wrapped(|ui| {
            if ui.button("Cancel").clicked() {
                c.confirm = false;
            }
            if ui
                .add(Button::new(RichText::new("Continue").color(INK).strong()).fill(PAPER))
                .clicked()
            {
                next = c.query(now, true);
            }
        });
    } else {
        ui.horizontal_wrapped(|ui| {
            let refresh = ui.add_enabled(c.pending.is_none(), Button::new("Refresh status"));
            manager.watch("Refresh desktop status", &refresh);
            if refresh.clicked() {
                next = c.query(now, false);
            }
            if c.can_ask() && ui.button("Request permissions…").clicked() {
                c.confirm = true;
            }
        });
    }
    if c.pending.is_some() || c.poll.is_some() {
        ui.ctx().request_repaint_after(Duration::from_millis(250));
    }
    next
}

impl Desktop {
    pub(super) fn check_external_owner(&mut self) {
        if self.settings.external.is_some() {
            let owner = !self.pinned && !self.windows.contains(&self.deck.active);
            self.settings.check_external(&mut self.deck, owner);
        }
    }

    pub(super) fn queued_recipe_owner(&self) -> bool {
        self.settings.open
            && !self.pinned
            && !self.trial_profile
            && self.deck.ready()
            && !self.windows.contains(&self.deck.active)
    }

    pub(super) fn live_messaging_owner(&self) -> bool {
        self.settings.open
            && !self.pinned
            && !self.trial_profile
            && self.deck.messaging_live
            && self.deck.epoch != 0
            && !self.deck.active.is_empty()
            && self.deck.switching.is_none()
            && !self.windows.contains(&self.deck.active)
    }

    pub(super) fn tick_server(&mut self, ctx: &Context) {
        let Some(panel) = self.server.as_mut() else {
            return;
        };
        if self.pinned || self.windows.contains(&self.deck.active) || !panel.active(&self.deck) {
            self.settings.server = false;
            self.server = None;
            return;
        }
        panel.tick(&self.deck, Instant::now());
        let uncertainty = panel.take_uncertainty();
        if !self.settings.server && !panel.saving() {
            self.server = None;
        } else if panel.watching() {
            ctx.request_repaint_after(Duration::from_millis(300));
        }
        if let Some(notice) = uncertainty {
            self.deck.notice = notice.into();
            let options = self.deck.refresh_models();
            self.post(Some(options));
        }
    }

    #[cfg(any(target_os = "windows", target_os = "linux"))]
    pub(super) fn post_managed_browser(&mut self, command: Value) {
        #[cfg(feature = "smoke")]
        if std::env::var("VARIANT1_NATIVE_MANAGED_ONLY").as_deref() == Ok("1") {
            assert!(matches!(
                command["type"].as_str(),
                Some(
                    "browser:host:register-managed" | "browser:settings:get" | "browser:state:get"
                )
            ));
        }
        let now = Instant::now();
        let permitted = !self.pinned
            && (self.deck.managed_browser.permits(&command, now)
                || self.permits_managed_preview(&command, now)
                || (self.settings.open
                    && !self.windows.contains(&self.deck.active)
                    && self
                        .settings
                        .managed
                        .as_ref()
                        .is_some_and(|p| p.permits(&self.deck, &command, now))));
        let receipt = json!({"type":"error","request_id":command["request_id"]});
        if (!permitted || !Link::send(self.link.as_ref(), self.deck.epoch, command))
            && !self.managed_failed(&receipt)
        {
            self.receive_managed_browser(&receipt);
        }
    }

    #[cfg(any(target_os = "windows", target_os = "linux"))]
    pub(super) fn receive_managed_browser(&mut self, msg: &Value) -> bool {
        let browser = msg["type"]
            .as_str()
            .is_some_and(|ty| ty.starts_with("browser:"));
        if !browser && msg["type"] != "error" {
            return false;
        }
        let now = Instant::now();
        if self.deck.managed_browser.receive(msg, now) {
            return true;
        }
        if let Some(panel) = &mut self.settings.managed
            && panel.expects(msg)
        {
            if self.settings.open && !self.pinned && !self.windows.contains(&self.deck.active) {
                let command = panel.receive(&self.deck, msg, now);
                self.post(command);
            }
            return true;
        }
        browser
    }

    fn settings_page(&mut self, page: Page) -> Option<Value> {
        if !page.enabled(&self.deck) {
            return None;
        }
        if self.settings_receipts.waiting(page)
            || (self.settings.page() == page && self.settings.saving())
        {
            self.note_settings_change(format!(
                "Waiting for {}. Check the result before making another change.",
                page.name()
            ));
            return None;
        }
        self.menu = false;
        self.leave_settings();
        self.settings = Settings {
            open: true,
            ..Default::default()
        };
        let now = Instant::now();
        match page {
            Page::General => (),
            Page::Usage => {
                if self.pinned || self.windows.contains(&self.deck.active) {
                    return None;
                }
                let (panel, cmd) = usage::Panel::open(&self.deck, now)?;
                self.settings.usage = Some(Box::new(panel));
                return Some(cmd);
            }
            Page::External => {
                if self.pinned || self.windows.contains(&self.deck.active) {
                    return None;
                }
                let (panel, cmd) = external::Panel::open(&self.deck, now)?;
                self.settings.external = Some(Box::new(panel));
                return Some(cmd);
            }
            Page::Guide => self.settings.guide = true,
            Page::Plugins => {
                if self.pinned || self.trial_profile || self.windows.contains(&self.deck.active) {
                    return None;
                }
                if !self.deck.plugin_review {
                    self.settings.plugins = plugins::Panel::new(&self.deck).map(Box::new);
                    return None;
                }
                let (panel, cmd) = plugins::Panel::open(&self.deck, now)?;
                self.settings.plugins = Some(Box::new(panel));
                return Some(cmd);
            }
            Page::Routing => {
                if self.pinned || self.windows.contains(&self.deck.active) {
                    return None;
                }
                let (panel, cmd) = routing::Panel::open(&self.deck, now);
                self.settings.routing = Some(Box::new(panel));
                return Some(cmd);
            }
            Page::ServiceKeys => {
                if self.pinned || self.windows.contains(&self.deck.active) {
                    return None;
                }
                let (panel, cmd) = service_keys::Panel::open(&self.deck, now)?;
                self.settings.service_keys = Some(Box::new(panel));
                return Some(cmd);
            }
            Page::WebSearch => {
                if self.pinned || self.windows.contains(&self.deck.active) {
                    return None;
                }
                let (panel, request) = web_search::Panel::open(&self.deck, now)?;
                self.settings.search = Some(Box::new(panel));
                return Some(request);
            }
            Page::Diagnostics => {
                if !self.pinned && !self.windows.contains(&self.deck.active) {
                    self.settings.diagnostics =
                        Some(Box::new(diagnostics::Panel::new(self.deck.epoch)));
                }
            }
            Page::Accounts => self.settings.accounts = true,
            Page::Control => self.settings.control = Some(Control::default()),
            Page::Mcp => self.settings.mcp = mcp::Panel::open(&self.deck, self.trial_profile),
            Page::Server => {
                if self.pinned || self.windows.contains(&self.deck.active) {
                    return None;
                }
                self.settings.server = true;
                if self
                    .server
                    .as_ref()
                    .is_some_and(|p| p.active(&self.deck) && p.saving())
                {
                    return None;
                }
                let (panel, read) = crate::local_server::Panel::open(&self.deck, now)?;
                self.server = Some(panel);
                return Some(read);
            }
            Page::Messaging => {
                if self.pinned || self.windows.contains(&self.deck.active) {
                    return None;
                }
                let (mut panel, command) = crate::messaging::Panel::open(self.deck.epoch, now)?;
                if self.live_messaging_owner() {
                    panel.enable_live(&self.deck.active);
                }
                self.settings.messaging = Some(panel);
                return Some(command);
            }
            Page::Peers => {
                if self.pinned || self.windows.contains(&self.deck.active) {
                    return None;
                }
                let (panel, command) =
                    crate::peers::Panel::open(&self.deck, now, self.trial_profile)?;
                self.settings.peers = Some(panel);
                return Some(command);
            }
            #[cfg(target_os = "macos")]
            Page::Browser => {
                self.settings.browser = true;
                self.browser.preferences.confirm_default = false;
                self.browser.preferences.cancel_managed();
                return self.browser.preferences.refresh(&self.deck, now);
            }
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            Page::Browser => {
                if self.pinned || self.windows.contains(&self.deck.active) {
                    return None;
                }
                let (panel, cmd) = crate::managed_browser::Panel::open(&self.deck, now)?;
                self.settings.browser = true;
                self.settings.managed = Some(panel);
                return Some(cmd);
            }
            Page::Local => {
                if self.pinned
                    || self.windows.contains(&self.deck.active)
                    || self.deck.switching.is_some()
                {
                    return None;
                }
                let panel = self.settings.local.get_or_insert_default();
                panel.viewer = self.deck.active.clone();
                panel.startup_supported = self.deck.prewarm_review && !self.trial_profile;
                return panel.refresh(now);
            }
            Page::Recipes => {
                let owner = self
                    .queued_recipe_owner()
                    .then_some((self.deck.epoch, self.deck.active.as_str()));
                let panel = self.settings.recipes.get_or_insert_default();
                panel.bind(owner);
                return panel.refresh(now);
            }
            Page::Voice => {
                let (panel, query) = crate::voice::Panel::open(&self.deck, now);
                self.settings.voice = Some(panel);
                return Some(query);
            }
        }
        None
    }

    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    pub(super) fn menu_preferences(&mut self, action: crate::tray::Action) {
        use crate::tray::Action;
        let logs = match action {
            Action::Settings => false,
            Action::LiveLogs => true,
            Action::Show | Action::Quit => return,
        };
        self.open_general(logs);
    }

    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    fn open_general(&mut self, logs: bool) {
        #[cfg(target_os = "macos")]
        if self.trace_reviewing() || self.browser.preferences.busy() {
            return;
        }
        if !self.activity_visible()
            || self.footer_ui.blocking()
            || self.quit_active()
            || self.menu
            || self.tasks.open
            || self.attachments.busy()
            || self.voice_modal_active()
            || self.computer.pending.is_some()
            || self.reviews.pending.is_some()
            || self.deck.library.edit.is_some()
            || self.deck.deletion.active()
            || self.deck.setting.is_some()
            || self.deck.questions.pending(&self.deck.active)
            || self.continuity.release_preview().is_some()
            || self.console.confirming()
            || matches!(
                self.deck.recovery.status(),
                Some(crate::deck::recovery::Status::Review(_))
            )
        {
            return;
        }
        self.settings.menu_open(logs);
    }

    pub(super) fn preferences(&mut self, ctx: &Context) {
        if !self.settings.open {
            return;
        }
        let pending = (self.settings.external.is_none() && self.settings.saving())
            .then(|| self.settings.page());
        let owner = self
            .queued_recipe_owner()
            .then_some((self.deck.epoch, self.deck.active.as_str()));
        if let Some(panel) = self.settings.recipes.as_mut() {
            panel.bind(owner);
        }
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        if self.settings.managed.as_ref().is_some_and(|p| {
            self.pinned || self.windows.contains(&self.deck.active) || !p.valid(&self.deck)
        }) {
            self.settings.managed = None;
            self.settings.browser = false;
        }
        if self.settings.usage.as_ref().is_some_and(|p| {
            self.pinned || self.windows.contains(&self.deck.active) || !p.current(&self.deck)
        }) {
            self.settings.usage = None;
        }
        self.check_external_owner();
        if self.settings.plugins.as_ref().is_some_and(|p| {
            self.pinned
                || self.trial_profile
                || self.windows.contains(&self.deck.active)
                || !p.current(&self.deck)
        }) {
            self.settings.plugins = None;
        }
        if self.settings.routing.as_ref().is_some_and(|p| {
            self.pinned || self.windows.contains(&self.deck.active) || !p.current(&self.deck)
        }) {
            self.settings.routing = None;
        }
        if self.settings.search.as_ref().is_some_and(|p| {
            self.pinned || self.windows.contains(&self.deck.active) || !p.current(&self.deck)
        }) {
            self.settings.search = None;
        }
        if self.settings.service_keys.as_ref().is_some_and(|p| {
            self.pinned || self.windows.contains(&self.deck.active) || !p.current(&self.deck)
        }) {
            self.settings.service_keys = None;
        }
        if self.settings.local.as_ref().is_some_and(|panel| {
            self.pinned
                || self.deck.epoch == 0
                || self.deck.switching.is_some()
                || self.deck.active != panel.viewer
                || self.windows.contains(&panel.viewer)
        }) {
            self.settings.local = None;
        }
        if self.settings.messaging.as_ref().is_some_and(|panel| {
            panel.live_owner.is_some()
                && (!self.live_messaging_owner()
                    || !panel.live_current(&self.deck.active, self.deck.epoch))
        }) {
            self.settings.messaging = None;
        }
        if self.pinned || self.windows.contains(&self.deck.active) {
            self.settings.peers = None;
            self.settings.messaging = None;
            self.settings.diagnostics = None;
        }
        if let Some(page) = pending
            && !self.settings.saving()
        {
            self.note_settings_change(format!(
                "{} · Change unconfirmed. Check the current settings before trying again.",
                page.name()
            ));
        }
        let mut close = false;
        let mut next = None;
        let mut pick = false;
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        let mut preview = None;
        let mut command = None;
        let mut checks = None;
        let allow_logs = self.activity_visible() && self.settings.page() == Page::General;
        self.settings.live_logs &= allow_logs;
        let modal = Modal::new(Id::unique("preferences"))
            .frame(Frame::new().fill(PANEL).inner_margin(20).stroke((1., EDGE)))
            .show(ctx, |ui| {
                ui.set_width((ctx.content_rect().width() - 78.).clamp(280., 780.));
                ui.set_height((ctx.content_rect().height() - 76.).clamp(260., 536.));
                ui.horizontal(|ui| {
                    ui.heading(if self.settings.live_logs {
                        "Live Logs"
                    } else {
                        "Settings"
                    });
                    if self.settings_receipts.pending() {
                        ui.spinner()
                            .on_hover_text("Waiting for a settings change to be confirmed.");
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let button = ui.add(Button::new("Close").frame(false));
                        self.manager.watch("Close settings", &button);
                        close = button.clicked();
                        if allow_logs {
                            let label = if self.settings.live_logs {
                                "Back"
                            } else {
                                "Live Logs"
                            };
                            let button = ui.button(label);
                            self.manager.watch(label, &button);
                            if button.clicked() {
                                self.settings.live_logs = !self.settings.live_logs;
                            }
                        }
                    });
                });
                let latest = &self.settings_receipts.latest;
                if !latest.is_empty() && latest == &self.deck.notice {
                    ui.add(Label::new(latest.as_str()).truncate())
                        .on_hover_text(latest.as_str());
                }
                ui.add_space(6.);
                ui.separator();
                ui.add_space(7.);
                if self.settings.live_logs {
                    self.activity.panel(ui);
                    return;
                }
                let current = self.settings.page();
                let (bounds, selected) = navigation::sections(
                    ui,
                    current,
                    !self.pinned && !self.windows.contains(&self.deck.active),
                    &self.deck,
                    &mut self.manager,
                );
                if let Some(page) = selected {
                    next = Some(page);
                    return;
                }
                let ui = &mut sub(ui, bounds, "settings content");
                ScrollArea::vertical()
                    .id_salt((
                        "preferences",
                        self.settings
                            .voice
                            .as_ref()
                            .map(|p| (p.show_keys, p.review().is_some())),
                        current,
                        self.settings.mcp.is_some(),
                        (
                            self.settings.messaging.as_ref().map(|p| p.serial),
                            self.settings.search.as_ref().map(|p| p.serial),
                            self.settings.service_keys.as_ref().map(|p| p.serial),
                            self.settings.plugins.as_ref().map(|p| p.serial),
                            self.settings.external.as_ref().map(|p| p.serial),
                            self.settings
                                .usage
                                .as_ref()
                                .map(|p| (p.days, p.show_performance)),
                        ),
                        self.settings.peers.as_ref().map(|panel| panel.serial),
                        self.server.as_ref().map(|panel| panel.reviewing()),
                        self.accounts
                            .as_ref()
                            .map(|panel| std::mem::discriminant(&panel.stage)),
                        self.settings.local.as_ref().map(|l| {
                            (
                                l.review().is_some(),
                                l.startup.as_deref().map(std::mem::discriminant),
                                l.engine.as_ref().map(|p| p.review().is_some()),
                                l.hub.as_ref().map(|p| p.serial),
                            )
                        }),
                        self.settings
                            .recipes
                            .as_ref()
                            .map(|p| (p.draft.is_some(), p.review().is_some())),
                    ))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_space(5.);
                        if self.settings.guide {
                            match self.setup_page(ui) {
                                Some(setup::Action::Page(page)) => next = Some(page),
                                Some(setup::Action::Choose) => pick = true,
                                None => (),
                            }
                        } else if let Some(panel) = self.settings.diagnostics.as_mut() {
                            checks = panel.draw(ui, self.deck.epoch, &mut self.manager);
                        } else if let Some(panel) = self.settings.usage.as_mut() {
                            command = panel.draw(ui, Instant::now());
                        } else if let Some(panel) = self.settings.search.as_mut() {
                            command = panel.draw(ui, &mut self.manager, Instant::now());
                        } else if let Some(panel) = self.settings.service_keys.as_mut() {
                            command = panel.draw(ui, &mut self.manager, Instant::now());
                        } else if let Some(panel) = self.settings.external.as_mut() {
                            command = panel.draw(
                                ui,
                                &self.deck,
                                self.trial_profile,
                                &mut self.manager,
                                Instant::now(),
                            );
                        } else if let Some(panel) = self.settings.plugins.as_mut() {
                            command = panel.draw(ui, &mut self.manager, Instant::now());
                        } else if let Some(panel) = self.settings.routing.as_mut() {
                            command = panel.draw(ui, &mut self.manager, Instant::now());
                        } else if let Some(c) = self.settings.control.as_mut() {
                            command = controls(ui, c, &mut self.manager, self.deck.epoch > 0);
                        } else if self.settings.server {
                            if let Some(panel) = &mut self.server {
                                command = server::draw(ui, panel, &self.deck, &mut self.manager);
                            }
                        } else if let Some(panel) = &mut self.settings.messaging {
                            command =
                                messaging::draw(ui, panel, self.deck.epoch, &mut self.manager);
                        } else if let Some(panel) = &mut self.settings.peers {
                            command = peers::draw(ui, panel, &self.deck, &mut self.manager);
                        } else if let Some(mcp) = &mut self.settings.mcp {
                            command = mcp.draw(ui, &self.deck, &mut self.manager);
                        } else if let Some(panel) = self.settings.local.as_mut() {
                            if let Some(cmd) = local_models::draw(ui, panel, &mut self.manager) {
                                command = Some(cmd);
                            }
                        } else if let Some(panel) = self.settings.recipes.as_mut() {
                            if let Some(cmd) = recipes::draw(ui, panel, &mut self.manager) {
                                command = Some(cmd);
                            }
                        } else if let Some(panel) = self.settings.voice.as_mut() {
                            if let Some(cmd) = voice::draw(ui, &self.deck, panel, &mut self.manager)
                            {
                                command = Some(cmd);
                            }
                            #[cfg(target_os = "macos")]
                            if !self.speech.notice.is_empty() {
                                ui.weak(self.speech.notice);
                            }
                        } else if self.settings.accounts {
                            command = self.account_settings(ui);
                        } else if self.settings.browser {
                            #[cfg(target_os = "macos")]
                            if let Some(cmd) = self.browser_settings(ui) {
                                command = Some(cmd);
                            }
                            #[cfg(any(target_os = "windows", target_os = "linux"))]
                            if let Some(panel) = &mut self.settings.managed {
                                command =
                                    panel.draw(ui, &self.deck, Instant::now(), |name, button| {
                                        self.manager.watch(name, button)
                                    });
                                if self.attachments.managed_available
                                    && let Some(revision) = panel.preview_revision(&self.deck)
                                    && self.managed_review_button(ui)
                                {
                                    preview = Some(revision);
                                }
                            }
                        } else {
                            ui.strong("Appearance");
                            ui.checkbox(&mut self.animate, "Animate the welcome screen");
                            ui.add_space(6.);
                            ui.strong("Desktop");
                            ui.label("Rust host with native services");
                            #[cfg(any(
                                target_os = "macos",
                                target_os = "windows",
                                target_os = "linux"
                            ))]
                            self.status_menu.preferences(
                                ui,
                                self.pinned,
                                self.trial_profile,
                                self.deck.epoch != 0,
                            );
                            #[cfg(target_os = "macos")]
                            if !self.pinned && !self.trial_profile && self.deck.epoch != 0 {
                                self.settings.login.show(ui, &self.config);
                            }
                            ui.weak("Native profile");
                            ui.add(
                                Label::new(self.config.data.display().to_string())
                                    .wrap()
                                    .selectable(true),
                            );
                            #[cfg(target_os = "macos")]
                            ui.weak("Each chat keeps its own tabs. Website sign-ins end at Quit.");
                            ui.separator();
                            ui.label("Enter to send    ·    Shift + Enter for a new line");
                            if !self.pinned {
                                ui.separator();
                                self.settings
                                    .about
                                    .show(ui, self.application_version.as_deref());
                            }
                        }
                    });
            });
        if close || modal.should_close() {
            self.leave_settings();
            self.settings.toggle();
        } else if let Some(page) = next {
            let query = self.settings_page(page);
            self.post(query);
            ctx.request_repaint();
        } else if pick {
            self.settings.toggle();
            self.list_only = false;
            self.dock.focus = Pane::Chat;
            self.models.open();
            self.menu = true;
            ctx.request_repaint();
        } else if let Some(queries) = checks {
            for query in queries {
                self.post(Some(query));
            }
        } else {
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            if let Some(revision) = preview {
                self.settings.toggle();
                self.review_managed_tabs(Some(revision));
                ctx.request_repaint();
                return;
            }
            self.post(command);
        }
    }
}

#[cfg(test)]
#[path = "settings_tests.rs"]
mod tests;

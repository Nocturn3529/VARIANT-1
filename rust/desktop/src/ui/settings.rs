pub(super) mod about;
mod appearance;
mod chrome;
#[cfg(target_os = "macos")]
mod folders;
pub(super) use appearance::{compact, reduced_motion, welcome_scene};
#[cfg(target_os = "macos")]
use folders::Folder;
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
pub(super) use navigation::{GROUPS, Page};
use serde_json::json;
use std::time::Instant;
use uuid::Uuid;

#[derive(Default)]
pub(crate) struct Settings {
    pub open: bool,
    about: about::About,
    about_open: bool,
    find: Option<String>,
    #[cfg(target_os = "macos")]
    folders: folders::Folders,
    pub(super) credential_access: bool,
    pub(super) go_models: bool,
    #[cfg(target_os = "macos")]
    login: crate::login::Preferences,
    live_logs: bool,
    control: Option<Control>,
    diagnostics: Option<Box<diagnostics::Panel>>,
    health: diagnostics::Health,
    external: Option<Box<external::Panel>>,
    external_switch: Option<(u64, String)>,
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
            || self.search.as_ref().is_some_and(|p| p.editing())
            || self.peers.as_ref().is_some_and(|p| p.editing_message())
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
        self.external_switch = None;
        self.about = about::About::default();
        self.health = diagnostics::Health::default();
        self.usage = None;
        self.routing = None;
        self.plugins = None;
        self.search = None;
        self.service_keys = None;
        self.accounts = false;
        self.go_models = false;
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
        if value["type"] == "desktop:health" {
            self.health.receive(value);
            return true;
        }
        if value["type"] == "desktop:release:result" {
            self.about.receive(value, Instant::now());
            return true;
        }
        if self
            .local
            .as_mut()
            .is_some_and(|p| p.receive_capabilities(value, Instant::now()))
        {
            return true;
        }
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
        if self.about.receive(value, Instant::now()) {
            return true;
        }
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
            ui.label(RichText::new(label).monospace().color(color));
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
    forms::section(ui, "Driver");
    forms::inset(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            forms::subheading(ui, "CuaDriver");
            if !info.version.is_empty() {
                ui.label(RichText::new(&info.version).monospace().weak());
            }
            ui.label(RichText::new(label).monospace().color(color));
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
        forms::section(ui, "macOS permissions");
        grant(ui, "Accessibility", info.access);
        ui.separator();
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
        forms::subheading(ui, "Request access for CuaDriver?");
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

    pub(super) fn settings_page(&mut self, page: Page) -> Option<Value> {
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
            Page::About => {
                self.settings.about_open = true;
                if !self.pinned
                    && !self.windows.contains(&self.deck.active)
                    && self.deck.recovery.native
                    && self.deck.epoch > 0
                {
                    return Some(self.settings.health.refresh());
                }
            }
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
                    if self.deck.recovery.native {
                        return Some(self.settings.health.refresh());
                    }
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
                let (mut panel, command) =
                    crate::peers::Panel::open(&self.deck, now, self.trial_profile)?;
                panel.lookups = self.settings_receipts.peer_lookups.clone();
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
        if self.deck.switching.is_none()
            && let Some((epoch, target)) = self.settings.external_switch.take()
        {
            if epoch == self.deck.epoch
                && target == self.deck.active
                && !self.pinned
                && !self.windows.contains(&target)
                && let Some((panel, query)) = external::Panel::open(&self.deck, Instant::now())
            {
                self.settings.external = Some(Box::new(panel));
                self.post(Some(query));
            } else {
                self.note_settings_change("Couldn’t open context for that session.".into());
            }
        }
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
        let mut peer_chat = None;
        let mut credential_access = false;
        #[cfg(target_os = "macos")]
        let reveal = !self.pinned
            && !self.trial_profile
            && self.deck.epoch > 0
            && !self.windows.contains(&self.deck.active);
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        let mut preview = None;
        let mut command = None;
        let mut checks = None;
        let mut run_health = false;
        let mut focus_find = false;
        let allow_logs = self.activity_visible() && self.settings.page() == Page::General;
        self.settings.live_logs &= allow_logs;
        if !Popup::is_any_open(ctx) && !self.settings.live_logs {
            if self.settings.find.is_some()
                && ctx.input_mut(|i| take_key(i, Modifiers::NONE, Key::Escape))
            {
                self.settings.find = None;
            } else if !self.settings.editing()
                && !self.settings.saving()
                && ctx.input_mut(|i| take_key(i, Modifiers::COMMAND, Key::F))
            {
                self.settings.find = Some(String::new());
                focus_find = true;
            }
        }
        let id = Id::unique("preferences");
        let modal = Modal::new(id)
            .area(Modal::default_area(id).fade_in(false))
            .backdrop_color(Color32::from_black_alpha(168))
            .frame(
                Frame::new()
                    .fill(PANEL)
                    .inner_margin(0)
                    .corner_radius(0)
                    .stroke((1., Color32::from_gray(64)))
                    .shadow(ctx.global_style().visuals.window_shadow),
            )
            .show(ctx, |ui| {
                let size = chrome::bounds(ctx.content_rect().size());
                ui.set_min_size(size);
                ui.set_max_size(size);
                forms::settings_style(ui, compact(ctx));
                let current = self.settings.page();
                let (bounds, selected) = navigation::sections(
                    ui,
                    current,
                    !self.pinned && !self.windows.contains(&self.deck.active),
                    &self.deck,
                    &mut self.manager,
                );
                if let Some(page) = selected {
                    if page != current {
                        next = Some(page);
                        ctx.request_discard("Settings page changed");
                        return;
                    }
                    self.settings.find = None;
                    self.settings.live_logs = false;
                }
                let pad = if bounds.width() < 460. {
                    12.
                } else if bounds.width() < 610. {
                    20.
                } else {
                    28.
                };
                let bounds =
                    bounds.shrink2(vec2(pad, if bounds.height() < 520. { 10. } else { 20. }));
                let ui = &mut sub(ui, bounds, "settings content");
                focus_find |= self.settings.find.is_none();
                close = self.settings_header(ui, allow_logs, current);
                if self.settings.live_logs {
                    self.activity.panel(ui);
                    return;
                }
                if let Some(query) = &mut self.settings.find {
                    let query_id = ui.make_persistent_id("settings query");
                    if focus_find {
                        ui.memory_mut(|m| m.request_focus(query_id));
                    }
                    let open_first = ui.memory(|m| m.has_focus(query_id))
                        && ui.input_mut(|i| take_key(i, Modifiers::NONE, Key::Enter));
                    ui.add(
                        TextEdit::singleline(query)
                            .id(query_id)
                            .margin(Margin::symmetric(12, 8))
                            .hint_text("Search pages and settings")
                            .char_limit(80)
                            .desired_width(f32::INFINITY),
                    );
                    next = navigation::find::results(
                        ui,
                        query,
                        &self.deck,
                        !self.pinned && !self.windows.contains(&self.deck.active),
                        open_first,
                    );
                    return;
                }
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
                        ui.add_space(1.);
                        if self.settings.guide {
                            match self.setup_page(ui) {
                                Some(setup::Action::Page(page)) => next = Some(page),
                                Some(setup::Action::Choose) => pick = true,
                                None => (),
                            }
                        } else if let Some(panel) = self.settings.diagnostics.as_mut() {
                            self.settings.health.draw(ui, &self.deck);
                            checks = panel.draw(ui, self.deck.epoch, &mut self.manager);
                        } else if let Some(panel) = self.settings.usage.as_mut() {
                            command = panel.draw(ui, Instant::now());
                        } else if let Some(panel) = self.settings.search.as_mut() {
                            command = panel.draw(ui, &mut self.manager, Instant::now());
                            if panel.show_keys_link()
                                && Page::ServiceKeys.available(
                                    &self.deck,
                                    !self.pinned && !self.windows.contains(&self.deck.active),
                                )
                            {
                                ui.separator();
                                if ui.button("Manage service keys…").clicked() {
                                    next = Some(Page::ServiceKeys);
                                }
                            }
                        } else if let Some(panel) = self.settings.service_keys.as_mut() {
                            command = panel.draw(ui, &mut self.manager, Instant::now());
                            if command.is_none() && !panel.editing() && !panel.saving() {
                                ui.horizontal_wrapped(|ui| {
                                    for page in [Page::Accounts, Page::WebSearch, Page::Local] {
                                        let label = if page == Page::Accounts {
                                            "Credential access"
                                        } else {
                                            page.name()
                                        };
                                        if page.available(
                                            &self.deck,
                                            !self.pinned
                                                && !self.windows.contains(&self.deck.active),
                                        ) && ui.button(label).clicked()
                                        {
                                            next = Some(page);
                                            credential_access = page == Page::Accounts;
                                        }
                                    }
                                });
                            }
                        } else if self.settings.external_switch.is_some() {
                            ui.weak("Switching sessions…");
                        } else if let Some(panel) = self.settings.external.as_mut() {
                            if let Some(chat) = panel.chat_jump(ui, &self.deck) {
                                self.change(Some(&chat));
                                if self.deck.switching.is_some() {
                                    self.settings.external = None;
                                    self.settings.external_switch = Some((self.deck.epoch, chat));
                                    ctx.request_repaint();
                                }
                            } else {
                                command = panel.draw(
                                    ui,
                                    &self.deck,
                                    self.trial_profile,
                                    &mut self.manager,
                                    Instant::now(),
                                );
                            }
                        } else if let Some(panel) = self.settings.plugins.as_mut() {
                            command = panel.draw(ui, &mut self.manager, Instant::now());
                            #[cfg(target_os = "macos")]
                            if panel.listing() {
                                self.settings.folders.show(
                                    ui,
                                    &self.config.data,
                                    reveal,
                                    &[Folder::Plugins],
                                );
                            }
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
                            command = peers::draw(
                                ui,
                                panel,
                                &self.deck,
                                &mut self.manager,
                                &mut peer_chat,
                            );
                        } else if let Some(mcp) = &mut self.settings.mcp {
                            command = mcp.draw(ui, &self.deck, &mut self.manager);
                        } else if let Some(panel) = self.settings.local.as_mut() {
                            if let Some(cmd) =
                                local_models::draw(ui, panel, &self.deck, &mut self.manager)
                            {
                                command = Some(cmd);
                            }
                            #[cfg(target_os = "macos")]
                            if !panel.changing() && panel.review().is_none() {
                                self.settings.folders.show(
                                    ui,
                                    &self.config.data,
                                    reveal,
                                    &[Folder::Models],
                                );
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
                            if reveal
                                && !panel.busy()
                                && panel.review().is_none()
                                && panel.sample_step().is_none()
                                && !panel.show_keys
                                && panel.state().is_some()
                            {
                                forms::section(ui, "Local voice models");
                                self.settings.folders.show(
                                    ui,
                                    &self.config.data,
                                    reveal,
                                    &[Folder::Whisper, Folder::Kokoro],
                                );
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
                        } else if self.settings.about_open {
                            if !self.pinned {
                                self.settings.about.show(
                                    ui,
                                    &self.logo,
                                    self.application_version.as_deref(),
                                );
                                let owner = !self.windows.contains(&self.deck.active);
                                command = self.settings.about.update_check(
                                    ui,
                                    self.application_version.as_deref(),
                                    owner
                                        && !self.trial_profile
                                        && self.deck.epoch > 0
                                        && self.deck.recovery.native,
                                );
                                self.settings.health.draw(ui, &self.deck);
                                if ui
                                    .add_enabled(
                                        Page::Diagnostics.available(&self.deck, owner),
                                        Button::new("Run full health check"),
                                    )
                                    .clicked()
                                {
                                    next = Some(Page::Diagnostics);
                                    run_health = true;
                                }
                            }
                            forms::section(ui, "Profile folder");

                            ui.add(
                                Label::new(
                                    RichText::new(self.config.data.display().to_string())
                                        .monospace(),
                                )
                                .wrap()
                                .selectable(true),
                            );
                            #[cfg(target_os = "macos")]
                            self.settings.folders.show(
                                ui,
                                &self.config.data,
                                reveal,
                                &[
                                    Folder::Profile,
                                    Folder::Configuration,
                                    Folder::Logs,
                                    Folder::Models,
                                    Folder::Plugins,
                                ],
                            );
                            #[cfg(target_os = "macos")]
                            ui.weak("Each chat keeps its own tabs. Website sign-ins end at Quit.");
                        } else {
                            appearance::controls(
                                ui,
                                &self.logo,
                                &self.config.data,
                                !self.pinned && !self.trial_profile && self.deck.epoch != 0,
                            );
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
                            if self.can_open_local_setup() {
                                forms::section(ui, "Local engine");
                                if forms::row(
                                    ui,
                                    "Local models",
                                    "Manage installed models and engine startup preferences.",
                                    160.,
                                    |ui| ui.button("Manage models"),
                                )
                                .clicked()
                                {
                                    next = Some(Page::Local);
                                }
                            }
                        }
                    });
            });
        if close || modal.should_close() {
            self.leave_settings();
            self.settings.toggle();
        } else if let Some(id) = peer_chat
            && command.is_none()
            && !self.settings.saving()
            && !self.settings.editing()
            && !self.pinned
            && self
                .settings
                .peers
                .as_ref()
                .is_some_and(|p| p.active(&self.deck) && !p.waiting())
        {
            self.leave_settings();
            self.settings.toggle();
            self.list_only = false;
            self.change(Some(&id));
            ctx.request_repaint();
        } else if let Some(page) = next {
            let query = self.settings_page(page);
            if run_health
                && let Some(panel) = self.settings.diagnostics.as_mut()
                && let Some(commands) = panel.run(self.deck.epoch, Instant::now())
            {
                for command in commands {
                    self.post(Some(command));
                }
            }
            if credential_access && self.settings.accounts {
                self.settings.credential_access = true;
            }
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
            if self.deck.recovery.native
                && !self.pinned
                && !self.windows.contains(&self.deck.active)
            {
                let refresh = self.settings.health.refresh();
                self.post(Some(refresh));
            }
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

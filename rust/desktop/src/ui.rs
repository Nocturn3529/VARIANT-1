mod accounts;
mod activity;
mod attachments;
mod automations;
#[cfg(target_os = "macos")]
mod browser_settings;
mod budget;
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
mod changes;
mod children;
mod commands;
mod composer;
mod computer;
mod console;
mod continuity;
#[cfg(target_os = "macos")]
mod dictation;
#[cfg(any(target_os = "linux", windows, test))]
pub(crate) mod directory;
mod dock;
use dock::{Dock, Pane};
mod engine;
mod exit;
#[cfg(target_os = "macos")]
pub(crate) use exit::install_quit;
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
mod files;
#[cfg(target_os = "macos")]
pub(crate) mod folder;
mod footer;
mod header;
mod history;
mod local_models;
mod mcp;
mod mentions;
#[cfg(target_os = "macos")]
mod native_menu;
mod picker;
#[cfg(target_os = "macos")]
mod playback;
mod provider_recovery;
mod recipes;
mod recovery;
mod replies;
mod review;
mod settings;
mod sidebar;
#[cfg(target_os = "macos")]
mod speech;
mod tab_image;
mod tools;
#[cfg(target_os = "macos")]
mod trace;
mod turns;
mod voice;
mod windows;
use crate::{
    art::*,
    deck::{Deck, turns::Pause},
    host::Config,
    transport::{Event as Wire, Link},
    widgets::*,
};
use eframe::egui::*;
use serde_json::Value;
use std::time::Duration;

// consume_key uses logical matching, which also accepts extra Shift and Alt.
// Match the modifiers on each event (keys may be released before this frame).
fn take_key(input: &mut InputState, chord: Modifiers, expected: Key) -> bool {
    let mut accepted = false;
    input.events.retain(|event| {
        if let Event::Key {
            key,
            pressed: true,
            modifiers,
            repeat,
            ..
        } = event
            && *key == expected
            && modifiers.matches_exact(chord)
        {
            accepted |= !*repeat || matches!(expected, Key::ArrowUp | Key::ArrowDown);
            return false;
        }
        true
    });
    accepted
}

#[cfg(target_os = "macos")]
fn menu_overlaps_page(ctx: &Context, bounds: Rect) -> bool {
    Popup::is_any_open(ctx)
        && ctx.memory(|memory| {
            memory.areas().visible_layer_ids().iter().any(|layer| {
                layer.order == Order::Foreground
                    && memory
                        .area_rect(layer.id)
                        .is_some_and(|r| r.intersects(bounds))
            })
        })
}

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
    job.wrap.max_rows = if text.starts_with(crate::deck::turns::LEGACY_SAVE)
        || text.starts_with(crate::deck::turns::LEGACY_RESUME)
    {
        7
    } else {
        4
    };
    p.layout_job(job)
}

pub struct Desktop {
    exit: exit::Exit,
    activity: activity::Activity,
    footer_ui: footer::Footer,
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    status_menu: crate::tray::Menu,
    #[cfg(target_os = "macos")]
    startup_window: crate::login::Start,
    focus_request: Option<crate::host::activation::Focus>,
    pub(crate) windows: windows::Windows,
    pinned: bool,
    pub(crate) trial_profile: bool,
    attachments: attachments::Picker,
    dock: Dock,
    pub deck: Deck,
    link: Option<Link>,
    application_version: Option<String>,
    config: Config,
    pub failure: Option<String>,
    logo: TextureHandle,
    sidebar: bool,
    list_only: bool,
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    pub(super) files: crate::workbench::Files,
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    file_preview: Option<files::Preview>,
    pinned_panel: Option<turns::Control>,
    #[cfg(target_os = "macos")]
    pub browser: crate::browser::Browser,
    #[cfg(windows)]
    pub(crate) browser: crate::windows_browser::Browser,
    pub menu: bool,
    pub(crate) settings: settings::Settings,
    settings_receipts: settings::Receipts,
    pub(crate) server: Option<Box<crate::local_server::Panel>>,
    pub(crate) accounts: Option<crate::accounts::Accounts>,
    pub(super) models: picker::Picker,
    pub(super) manager: sidebar::Manager,
    pub(super) tasks: crate::automations::Automations,
    pub(super) reviews: crate::review::Reviews,
    pub(super) computer: crate::review::ComputerReviews,
    pub(super) console: crate::console::Console,
    pub(super) continuity: crate::continuity::Continuity,
    recent: Option<crate::continuity::recent::Recent>,
    pub(super) tools: crate::tool_catalog::Tools,
    #[cfg(target_os = "macos")]
    pub(super) speech: crate::speech::Speech,
    #[cfg(target_os = "macos")]
    manual_reply: Option<Box<crate::voice::reply::Panel>>,
    #[cfg(target_os = "macos")]
    pub(super) dictation: Option<crate::voice::dictation::Dictation>,
    review_view: review::View,
    commands: Option<commands::Palette>,
    compose: composer::State,
    focus_search: bool,
    pub composer: Rect,
    pub send: Rect,
    pub model: Rect,
    #[cfg(feature = "smoke")]
    smoke: Option<crate::smoke::Smoke>,
}

pub(crate) fn desktop_style(ctx: &Context) {
    ctx.set_fonts(desktop_fonts());
    let mut visuals = Visuals::dark();
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1., SOFT_LINE);
    visuals.widgets.inactive.bg_fill = RAISED;
    visuals.widgets.inactive.weak_bg_fill = RAISED;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1., Color32::from_gray(54));
    visuals.widgets.inactive.fg_stroke.color = SECONDARY;
    visuals.widgets.hovered.bg_fill = EDGE;
    visuals.widgets.hovered.weak_bg_fill = EDGE;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1., Color32::from_gray(74));
    visuals.widgets.hovered.fg_stroke.color = PAPER;
    visuals.widgets.active.bg_fill = Color32::from_gray(54);
    visuals.widgets.active.weak_bg_fill = Color32::from_gray(54);
    visuals.widgets.active.fg_stroke.color = PAPER;
    visuals.window_corner_radius = CornerRadius::ZERO;
    visuals.menu_corner_radius = CornerRadius::ZERO;
    for widget in [
        &mut visuals.widgets.noninteractive,
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        widget.corner_radius = CornerRadius::ZERO;
    }
    visuals.weak_text_color = Some(MUTED);
    visuals.panel_fill = INK;
    visuals.window_fill = Color32::from_gray(23);
    visuals.extreme_bg_color = INK;
    visuals.selection.bg_fill = Color32::from_gray(60);
    visuals.selection.stroke = Stroke::new(1., PAPER);
    visuals.widgets.noninteractive.fg_stroke.color = PAPER;
    ctx.set_visuals(visuals);
    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = vec2(6., 4.);
        s.text_styles
            .insert(TextStyle::Small, FontId::proportional(10.5));
        s.text_styles
            .insert(TextStyle::Monospace, FontId::monospace(12.));
        s.text_styles.insert(TextStyle::Heading, semibold(15.));
        s.spacing.button_padding = vec2(7., 3.);
        s.text_styles
            .insert(TextStyle::Body, FontId::proportional(13.));
        s.text_styles
            .insert(TextStyle::Button, FontId::proportional(12.));
    });
}

impl Desktop {
    pub fn new(
        ctx: &Context,
        config: Config,
        activation: crate::host::activation::Focus,
        signal: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        desktop_style(ctx);
        #[cfg(target_os = "macos")]
        native_menu::install(ctx);
        let link = Link::launch(config.clone(), ctx.clone());
        let mut desktop = Self::surface(config, link, logo(ctx), false);
        desktop.focus_request = Some(activation);
        desktop.exit.signal = signal;
        #[cfg(target_os = "macos")]
        if crate::login::begin_hidden(&desktop.config, || desktop.status_menu.for_start(ctx)) {
            desktop.startup_window = crate::login::Start::Pending;
        }
        desktop
    }

    fn surface(config: Config, link: Link, logo: TextureHandle, pinned: bool) -> Self {
        Self {
            focus_request: None,
            exit: Default::default(),
            activity: Default::default(),
            settings_receipts: Default::default(),
            footer_ui: Default::default(),
            #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
            status_menu: Default::default(),
            #[cfg(target_os = "macos")]
            startup_window: Default::default(),
            windows: Default::default(),
            pinned,
            trial_profile: false,
            deck: Deck::default(),
            dock: Dock::default(),
            link: Some(link),
            application_version: None,
            #[cfg(target_os = "macos")]
            browser: crate::browser::Browser::new(&config.data),
            #[cfg(windows)]
            browser: crate::windows_browser::Browser::new(&config.data),
            models: if pinned {
                Default::default()
            } else {
                picker::Picker::load(&config.data)
            },
            config,
            failure: None,
            sidebar: true,
            list_only: false,
            #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
            files: Default::default(),
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            file_preview: None,
            pinned_panel: None,
            menu: false,
            settings: settings::Settings::default(),
            server: None,
            accounts: None,
            attachments: Default::default(),
            manager: sidebar::Manager::default(),
            tasks: crate::automations::Automations::default(),
            reviews: Default::default(),
            computer: Default::default(),
            console: Default::default(),
            continuity: Default::default(),
            recent: None,
            tools: Default::default(),
            #[cfg(target_os = "macos")]
            speech: Default::default(),
            #[cfg(target_os = "macos")]
            manual_reply: None,
            #[cfg(target_os = "macos")]
            dictation: None,
            review_view: Default::default(),
            commands: None,
            compose: Default::default(),
            focus_search: false,
            logo,
            composer: Rect::NOTHING,
            send: Rect::NOTHING,
            model: Rect::NOTHING,
            #[cfg(feature = "smoke")]
            smoke: if pinned {
                None
            } else {
                crate::smoke::Smoke::load()
            },
        }
    }

    pub fn post(&mut self, cmd: Option<Value>) {
        let Some(value) = cmd else {
            return;
        };
        if self.pinned
            && (!windows::allowed(&self.deck.active, &value)
                || !self.deck.permits_window_turn(&value))
        {
            return;
        }
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        if value["type"]
            .as_str()
            .is_some_and(|ty| ty.starts_with("browser:"))
        {
            self.post_managed_browser(value);
            return;
        }
        if self.trial_profile && mcp::trial_blocked(&value) {
            self.settings.failed(&value);
            return;
        }
        if value["type"] == "external-context:request" && value["operation"] == "export" {
            let receipt = serde_json::json!({"request_id":value["request_id"]});
            if self.pinned
                || self.windows.contains(&self.deck.active)
                || !self
                    .settings
                    .take_export(&self.deck, &value, std::time::Instant::now())
                || !Link::send(self.link.as_ref(), self.deck.epoch, value)
            {
                self.settings.failed(&receipt);
            }
            return;
        }
        if value["type"] == "inference:recipe:cancel-queued" {
            let receipt = serde_json::json!({"request_id":value["request_id"]});
            let owner = self
                .queued_recipe_owner()
                .then_some((self.deck.epoch, self.deck.active.as_str()));
            if !self
                .settings
                .recipes
                .as_ref()
                .is_some_and(|panel| panel.permits_queued(owner, &value, std::time::Instant::now()))
                || !Link::send(self.link.as_ref(), self.deck.epoch, value)
            {
                self.settings.failed(&receipt);
            }
            return;
        }
        if matches!(
            value["type"].as_str(),
            Some("model:usage:summary" | "performance:summary")
        ) && (!self.deck.usage_summary
            || (value["type"] == "performance:summary" && !self.deck.performance_summary)
            || !self.deck.ready()
            || value["session_id"] != self.deck.active
            || self.pinned
            || self.windows.contains(&self.deck.active))
        {
            self.settings.failed(&value);
            return;
        }
        if matches!(
            value["type"].as_str(),
            Some("searxng:status" | "searxng:start" | "searxng:stop")
        ) {
            if !self.deck.searxng_review
                || self.trial_profile
                || self.pinned
                || self.windows.contains(&self.deck.active)
            {
                self.settings.failed(&value);
                return;
            }
            #[cfg(feature = "smoke")]
            if std::env::var("VARIANT1_NATIVE_SMOKE").as_deref() == Ok("1") {
                assert_ne!(value["approved"], true);
            }
        }
        #[cfg(feature = "smoke")]
        if value["type"] == "web_search:choices:select"
            && std::env::var("VARIANT1_NATIVE_SMOKE").as_deref() == Ok("1")
        {
            let smoke = self
                .smoke
                .as_ref()
                .expect("Isolated search fixture required");
            self.settings.receive(&smoke.search_receipt(&value));
            return;
        }
        #[cfg(feature = "smoke")]
        if std::env::var("VARIANT1_NATIVE_SMOKE").as_deref() == Ok("1")
            && value["type"]
                .as_str()
                .is_some_and(|kind| kind.starts_with("local-models:"))
        {
            if crate::smoke::hub::enabled() && value["type"] != "local-models:get" {
                let smoke = self
                    .smoke
                    .as_ref()
                    .expect("Isolated model library fixture required");
                let ack = smoke.library_reply(&value);
                let library = self
                    .settings
                    .local
                    .as_mut()
                    .expect("Local models must be visible");
                assert!(library.receive(&ack, std::time::Instant::now()).is_none());
                return;
            }
            if std::env::var("VARIANT1_NATIVE_REMOVAL").as_deref() == Ok("1") {
                self.smoke
                    .as_ref()
                    .expect("Isolated removal fixture required")
                    .guard_removal(&value);
            } else {
                assert!(matches!(
                    value["type"].as_str(),
                    Some("local-models:get" | "local-models:activate" | "local-models:eject")
                ));
            }
        }
        if value["type"]
            .as_str()
            .is_some_and(|kind| kind.starts_with("messaging:"))
        {
            #[cfg(feature = "smoke")]
            if value["type"] != "messaging:get" {
                assert_ne!(std::env::var("VARIANT1_NATIVE_SMOKE").as_deref(), Ok("1"));
            }
            let receipt = serde_json::json!({"client_request_id":value["client_request_id"]});
            if value["type"]
                .as_str()
                .is_some_and(|ty| ty.starts_with("messaging:live:"))
                && (!self.live_messaging_owner()
                    || !self.settings.messaging.as_ref().is_some_and(|panel| {
                        panel.live_current(&self.deck.active, self.deck.epoch)
                            && panel.live_request(&value)
                    }))
            {
                self.settings.failed(&receipt);
                return;
            }
            if !Link::send(self.link.as_ref(), self.deck.epoch, value) {
                self.settings.failed(&receipt);
            }
            return;
        }
        #[cfg(target_os = "macos")]
        if matches!(
            value["type"].as_str(),
            Some("speech:sample" | "speech:sample:cancel")
        ) {
            let receipt = serde_json::json!({"request_id":value["request_id"]});
            if cfg!(feature = "smoke")
                || self.pinned
                || self.trial_profile
                || !self.deck.speech_sample
                || !self.settings.open
                || self.settings.voice.is_none()
                || self.windows.contains(&self.deck.active)
                || value["session_id"] != self.deck.active
                || !Link::send(self.link.as_ref(), self.deck.epoch, value)
            {
                self.settings.failed(&receipt);
            }
            return;
        }
        #[cfg(all(feature = "smoke", target_os = "macos"))]
        if matches!(
            value["type"].as_str(),
            Some("voice:transcribe" | "voice:transcribe:cancel")
        ) {
            if let (Some(smoke), Some(panel)) = (self.smoke.as_mut(), self.dictation.as_mut()) {
                let mut response = smoke.transcription(&value);
                panel.receive(&self.deck, &mut response, std::time::Instant::now());
            }
            return;
        }
        if matches!(
            value["type"].as_str(),
            Some("extension-v2:review-queued" | "extension-v2:cancel-queued")
        ) {
            let receipt = serde_json::json!({"request_id":value["request_id"]});
            if self.pinned
                || self.trial_profile
                || self.windows.contains(&self.deck.active)
                || !self.settings.permits_plugin_queue(&self.deck, &value)
                || !Link::send(self.link.as_ref(), self.deck.epoch, value)
            {
                self.settings.failed(&receipt);
            }
            return;
        }
        #[cfg(feature = "smoke")]
        if matches!(
            value["type"].as_str(),
            Some("extension-v2:confirm" | "extension-v2:install-reviewed")
        ) && std::env::var("VARIANT1_NATIVE_SMOKE").as_deref() == Ok("1")
        {
            assert_eq!(value["approved"], false);
            assert_eq!(
                std::env::var("VARIANT1_NATIVE_PLUGIN_REVIEW").as_deref(),
                Ok("1")
            );
            assert_eq!(value["item"]["package_id"], "local.skill-demo");
        }
        #[cfg(feature = "smoke")]
        if value["type"] == "external-context:request"
            && std::env::var("VARIANT1_NATIVE_SMOKE").as_deref() == Ok("1")
        {
            assert_eq!(
                std::env::var("VARIANT1_NATIVE_EXTERNAL_CONTEXT").as_deref(),
                Ok("1")
            );
            assert_eq!(value["chat_id"], self.deck.active);
            assert!(value.get("child_id").is_none());
            assert!(matches!(
                value["operation"].as_str(),
                Some("views" | "capture" | "status" | "read" | "search" | "expand")
            ));
        }
        #[cfg(feature = "smoke")]
        if matches!(
            value["type"].as_str(),
            Some("kernel:release:confirm" | "kernel:cell:confirm")
        ) && std::env::var("VARIANT1_NATIVE_SMOKE").as_deref() == Ok("1")
        {
            assert_eq!(value["approved"], false);
        }
        #[cfg(feature = "smoke")]
        if value["type"] == "local:prewarm:confirm"
            && std::env::var("VARIANT1_NATIVE_SMOKE").as_deref() == Ok("1")
        {
            assert_eq!(value["approved"], false);
            assert_eq!(
                std::env::var("VARIANT1_NATIVE_LOCAL_MODELS").as_deref(),
                Ok("1")
            );
        }
        #[cfg(feature = "smoke")]
        if matches!(
            value["type"].as_str(),
            Some(
                "inference:install"
                    | "provider-recovery:confirm"
                    | "service-keys:set"
                    | "service-keys:clear"
                    | "speech:credential:save"
                    | "inference:install:cancel"
                    | "cloud:custom-endpoint:validate"
                    | "peers:send"
                    | "peers:reply"
                    | "peers:grok:delivery"
                    | "peers:grok:setup"
                    | "peers:grok:sessions"
                    | "peers:grok:launch"
                    | "peers:grok:connect"
                    | "peers:grok:permission"
            )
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
                    | "desktop:release:check"
                    | "desktop:health:get"
                    | "external-context:request"
                    | "provider-recovery:edit"
                    | "provider-recovery:confirm"
                    | "model:usage:summary"
                    | "performance:summary"
                    | "extension-v2:confirm"
                    | "extension-v2:sources"
                    | "extension-v2:install-reviewed"
                    | "extension-v2:review"
                    | "local:prewarm:review"
                    | "local:prewarm:confirm"
                    | "service-keys:set"
                    | "service-keys:clear"
                    | "web_search:choices:select"
                    | "searxng:status"
                    | "searxng:start"
                    | "searxng:stop"
                    | "local-models:review"
                    | "local-models:confirm"
                    | "voice:transcribe"
                    | "speech:credential:save"
                    | "kernel:continuity:set"
                    | "kernel:release:confirm"
                    | "kernel:release:review"
                    | "kernel:recent:get"
                    | "kernel:cell:review"
                    | "kernel:cell:confirm"
                    | "kernel:capsule:inspect"
                    | "kernel:capsule:restore"
                    | "terminal:write"
                    | "peers:inspect"
                    | "capabilities:get"
                    | "cloud:custom-endpoint:validate"
                    | "peers:send"
                    | "peers:reply"
                    | "peers:grok:delivery"
                    | "peers:grok:setup"
                    | "peers:grok:sessions"
                    | "peers:grok:launch"
                    | "peers:grok:connect"
                    | "peers:grok:permission"
                    | "browser:managed:tabs:get"
                    | "browser:managed:capture"
                    | "browser:managed:confirm"
                    | "browser:trace:decision"
                    | "inference:attachment:get"
                    | "inference:attachment:connect"
                    | "inference:attachment:disconnect"
                    | "cloud:credential:set"
                    | "cloud:credential:apply"
                    | "cloud:custom-endpoint:apply"
            )
        ) {
            let receipt = serde_json::json!({"request_id":value["request_id"]});
            if !Link::send(self.link.as_ref(), self.deck.epoch, value)
                && !self.accounts.as_mut().is_some_and(|a| a.failed(&receipt))
                && !self.server.as_mut().is_some_and(|p| p.failed(&receipt))
                && !self.continuity.failed(&receipt)
                && !self.recent.as_mut().is_some_and(|r| r.failed(&receipt))
                && !self.console.failed(&receipt)
            {
                #[cfg(target_os = "macos")]
                if self.browser.preferences.failed(&receipt)
                    || self.managed_failed(&receipt)
                    || self.dictation.as_mut().is_some_and(|p| p.failed(&receipt))
                {
                    return;
                }
                self.settings.failed(&receipt);
            }
            return;
        }
        if matches!(
            value["type"].as_str(),
            Some("chat:history:before" | "chat:history:around")
        ) {
            Link::send_history(self.link.as_ref(), &mut self.deck, value);
            return;
        }
        if value["type"] == "chat"
            && (value.get("attachments").is_some() || value.get("references").is_some())
        {
            let receipt = serde_json::json!({"type":"chat","session_id":value["session_id"],"ticket_id":value["ticket_id"]});
            if Link::send(self.link.as_ref(), self.deck.epoch, value) {
                #[cfg(target_os = "macos")]
                self.speech.posted(&self.deck, &receipt);
            } else {
                self.deck.failed_send(&receipt);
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
        #[cfg(target_os = "macos")]
        if self.dictation.as_mut().is_some_and(|p| p.failed(&value)) {
            return;
        }
        if let Some(panel) = self.attachments.directory.as_mut() {
            panel.failed(&value);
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
    fn voice_modal_active(&self) -> bool {
        #[cfg(target_os = "macos")]
        if self.manual_reply.is_some() {
            return true;
        }
        self.dictating()
    }
    fn dictating(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.dictation.is_some()
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }
    pub fn change(&mut self, id: Option<&str>) {
        if self.pinned || id.is_some_and(|id| self.windows.focus(id)) {
            self.menu = false;
            return;
        }
        let cmd = self.deck.navigate(id);
        if let Some(request) = &cmd {
            self.compose.new_chat = if id.is_none() {
                request["request_id"]
                    .as_str()
                    .map(|key| (self.deck.epoch, key.to_owned()))
            } else {
                None
            };
        }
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
    #[cfg(windows)]
    fn browser_available(&self) -> bool {
        self.project_owner()
            && !self.trial_profile
            && self.deck.epoch != 0
            && !self.deck.active.is_empty()
    }

    fn web_open(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.browser.open
        }
        #[cfg(windows)]
        {
            self.browser.open && self.browser_available()
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            false
        }
    }
    fn files_open(&self) -> bool {
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        {
            self.files.open
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            false
        }
    }
    fn toggle_list(&mut self, width: f32, search: bool) {
        if self.compact(width) {
            self.list_only = search || !self.list_only;
        } else {
            self.sidebar = search || !self.sidebar;
        }
        self.menu = false;
        self.focus_search = search;
    }
    fn tick(&mut self, ctx: &Context) {
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        self.poll_files(ctx);
        for _ in 0..256 {
            let Some(event) = self.link.as_ref().and_then(|l| l.events.try_recv().ok()) else {
                break;
            };
            match event {
                Wire::Online {
                    epoch,
                    origin,
                    application_version,
                    chat_windows,
                    managed_capture: _managed,
                    #[cfg(any(target_os = "windows", target_os = "linux"))]
                    managed_browser_only,
                    #[cfg(any(target_os = "windows", target_os = "linux"))]
                    managed_browser_revoke,
                    web_search_choices,
                    searxng_review,
                    usage_summary,
                    performance_summary,
                    context_export,
                    service_key_review,
                    prewarm_review,
                    plugin_review,
                    plugin_queue,
                    kernel_release_review,
                    kernel_recent,
                    kernel_cell_review,
                    project_notebook,
                    turn_changes,
                    session_delete_review,
                    provider_recovery_edit,
                    automation_revision,
                    messaging_live,
                    exit_activity,
                    #[cfg(target_os = "macos")]
                    speech_sample,
                    #[cfg(target_os = "macos")]
                    speech_reply,
                    trial_profile,
                } => {
                    self.settings.discard_external(&mut self.deck);
                    self.application_version = application_version;
                    self.trial_profile = trial_profile;
                    self.activity.online(self.pinned, trial_profile);
                    self.exit.available = Some(exit_activity && !self.pinned);
                    self.windows.supported = chat_windows;
                    self.deck.bind_origin(&origin);
                    self.deck.recovery.native = true;
                    let cmd = self.deck.online(epoch);
                    self.deck.mention_owner =
                        self.deck.recovery.native && !self.pinned && !trial_profile;
                    self.deck.web_search_choices = web_search_choices;
                    self.deck.searxng_review = searxng_review && !trial_profile;
                    self.deck.usage_summary = usage_summary;
                    self.deck.performance_summary = performance_summary;
                    self.deck.context_export =
                        context_export && self.deck.recovery.native && !self.pinned;
                    #[cfg(feature = "smoke")]
                    if std::env::var("VARIANT1_NATIVE_SMOKE").as_deref() == Ok("1") {
                        self.deck.context_export = false;
                    }
                    self.deck.service_key_review = service_key_review;
                    self.deck.prewarm_review = prewarm_review;
                    self.deck.plugin_review = plugin_review;
                    self.deck.plugin_queue = plugin_queue && !self.pinned && !trial_profile;
                    self.deck.kernel_release_review = kernel_release_review;
                    self.deck.kernel_recent = kernel_recent && !self.pinned && !trial_profile;
                    self.deck.kernel_cell_review = self.deck.kernel_recent && kernel_cell_review;
                    self.deck.notebook.enabled = project_notebook && !self.pinned && !trial_profile;
                    self.deck.turn_changes = turn_changes && !trial_profile;
                    self.deck.session_delete_review =
                        session_delete_review && !self.pinned && !trial_profile;
                    self.deck.provider_recovery_edit =
                        provider_recovery_edit && !self.pinned && !trial_profile;
                    self.deck.automation_revision = automation_revision
                        && self.deck.recovery.native
                        && !self.pinned
                        && !trial_profile;
                    self.deck.messaging_live = messaging_live && !self.pinned && !trial_profile;
                    #[cfg(target_os = "macos")]
                    {
                        self.deck.speech_sample = speech_sample && !self.pinned && !trial_profile;
                        self.deck.speech_reply = speech_reply && self.deck.speech_sample;
                    }
                    self.drop_recent();
                    self.post(Some(cmd));
                    #[cfg(any(target_os = "windows", target_os = "linux"))]
                    if managed_browser_only && !self.pinned {
                        let register = self
                            .deck
                            .managed_browser
                            .register(managed_browser_revoke, std::time::Instant::now());
                        self.post(register);
                    }
                    #[cfg(target_os = "macos")]
                    {
                        let command = self.speech.connect(epoch, std::time::Instant::now());
                        self.post(Some(command));
                    }
                    let register = self.reviews.register(&mut self.deck);
                    self.post(Some(register));
                    let register = self.computer.register(&mut self.deck);
                    self.post(Some(register));
                    self.attachments.managed_available = _managed;
                    self.attachments.managed = None;
                    #[cfg(target_os = "macos")]
                    {
                        let register = self.browser.register(true);
                        self.post(Some(register));
                    }
                }
                Wire::Account(reply) => {
                    for command in self.account_commands(reply, std::time::Instant::now()) {
                        self.post(command);
                    }
                }
                Wire::Frame(mut value) => {
                    if !self.pinned
                        && !self.trial_profile
                        && !self.windows.contains(&self.deck.active)
                    {
                        self.activity.observe(&self.deck, &value);
                    }
                    self.poll_settings_receipts(Some(&value));
                    if self.footer_ui.receive(&value, &self.deck) {
                        continue;
                    }
                    self.check_external_owner();
                    if value["type"] == exit::RESULT {
                        self.exit.receive(&value);
                        continue;
                    }
                    if value["type"] == "chat:delete:result" {
                        self.receive_delete(&value);
                        continue;
                    }
                    #[cfg(target_os = "macos")]
                    if self.reply_event(&mut value) {
                        continue;
                    }
                    #[cfg(target_os = "macos")]
                    if value["type"] == "speech:sampled" {
                        if let Some(panel) = self.settings.voice.as_mut() {
                            panel.sampled(&self.deck, &value, std::time::Instant::now());
                        }
                        for key in ["audio", "expected_revision"] {
                            if let Some(Value::String(data)) = value.get_mut(key) {
                                zeroize::Zeroize::zeroize(data);
                            }
                        }
                        continue;
                    }
                    #[cfg(target_os = "macos")]
                    if value["type"] == "engine"
                        && value.get("voice").is_some()
                        && let Some(panel) = self.settings.voice.as_mut()
                    {
                        panel.drop_sample();
                    }
                    #[cfg(target_os = "macos")]
                    if self.trace_response(&mut value) {
                        continue;
                    }
                    if self.managed_response(ctx, &mut value) {
                        continue;
                    }
                    #[cfg(any(target_os = "windows", target_os = "linux"))]
                    if self.receive_managed_browser(&value) {
                        continue;
                    }
                    if value["type"] == "tools" && value["web_search"] == true {
                        self.settings.search_changed();
                        self.settings.service_keys_changed();
                        continue;
                    }
                    if value["type"] == "chat:window:state" {
                        self.settings.context_window(&mut self.deck, &value);
                        self.windows.receive(&value);
                        continue;
                    }
                    #[cfg(target_os = "macos")]
                    if let Some(panel) = self.dictation.as_mut() {
                        if matches!(
                            value["type"].as_str(),
                            Some("speech:settings" | "transcript")
                        ) {
                            #[cfg(feature = "smoke")]
                            if let Some(smoke) = &self.smoke {
                                smoke.recording_provider(&mut value);
                            }
                            panel.receive(&self.deck, &mut value, std::time::Instant::now());
                            continue;
                        }
                        if value["type"] == "error" && panel.failed(&value) {
                            continue;
                        }
                    }
                    if value["type"] == "inference:attachment" {
                        let refresh = !self.pinned
                            && !self.windows.contains(&self.deck.active)
                            && self.server.as_mut().is_some_and(|p| {
                                p.receive(&self.deck, &value, std::time::Instant::now())
                            });
                        if let Some(Value::String(token)) = value.pointer_mut("/review/review_id") {
                            zeroize::Zeroize::zeroize(token);
                        }
                        if refresh {
                            let query = self.deck.refresh_models();
                            self.post(Some(query));
                        }
                        continue;
                    }
                    if value["type"] == "error"
                        && self.server.as_mut().is_some_and(|p| p.failed(&value))
                    {
                        continue;
                    }
                    if matches!(
                        value["type"].as_str(),
                        Some("messaging:gateway" | "messaging:error" | "messaging:live:result")
                    ) {
                        let live = self.live_messaging_owner();
                        if !self.pinned
                            && !self.windows.contains(&self.deck.active)
                            && let Some(panel) = self.settings.messaging.as_mut()
                            && (panel.live_owner.is_none()
                                || (live && panel.live_current(&self.deck.active, self.deck.epoch)))
                        {
                            panel.receive(self.deck.epoch, &value, std::time::Instant::now());
                        }
                        if let Some(Value::String(proof)) = value.get_mut("review_id") {
                            zeroize::Zeroize::zeroize(proof);
                        }
                        if let Some(Value::String(proof)) = value.get_mut("pairing_guard") {
                            zeroize::Zeroize::zeroize(proof);
                        }
                        for path in ["/policy_review/changes", "/setup_review/changes"] {
                            for change in value
                                .pointer_mut(path)
                                .and_then(Value::as_array_mut)
                                .into_iter()
                                .flatten()
                            {
                                if let Some(Value::String(proof)) = change.get_mut("guard") {
                                    zeroize::Zeroize::zeroize(proof);
                                }
                            }
                        }
                        continue;
                    }
                    if matches!(
                        value["type"].as_str(),
                        Some("peers:result" | "peer:changed")
                    ) {
                        if let Some(panel) = self.attachments.directory.as_mut() {
                            panel.receive(&self.deck, &value, std::time::Instant::now());
                        }
                        let next = self
                            .settings
                            .peers
                            .as_mut()
                            .filter(|_| !self.pinned && !self.windows.contains(&self.deck.active))
                            .and_then(|panel| {
                                panel.receive(&self.deck, &value, std::time::Instant::now())
                            });
                        crate::peers::clear_private_fields(&mut value);
                        self.post(next);
                        continue;
                    }
                    if value["type"] == "transcript" {
                        continue;
                    }
                    if matches!(
                        value["type"].as_str(),
                        Some(
                            "speech:settings" | "speech:settings:saved" | "speech:credential:saved"
                        )
                    ) {
                        let now = std::time::Instant::now();
                        #[cfg(target_os = "macos")]
                        {
                            let read = self.speech.receive(&self.deck, &value, now);
                            self.post(read);
                        }
                        if let Some(panel) = self.settings.voice.as_mut() {
                            let next = panel.receive(&self.deck, &value, now);
                            self.post(next);
                        }
                        continue;
                    }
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
                        #[cfg(feature = "smoke")]
                        if crate::smoke::hub::enabled()
                            && let Some(smoke) = self.smoke.as_ref()
                        {
                            smoke.library_inventory(&mut value);
                        }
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
                    if matches!(
                        value["type"].as_str(),
                        Some("kernel:recent" | "kernel:cell:reviewed" | "kernel:cell:confirmed")
                    ) {
                        if let Some(panel) = &mut self.recent {
                            panel.receive(&self.deck, &value, std::time::Instant::now());
                        }
                        for path in ["/review/review_id", "/result/review_id"] {
                            if let Some(Value::String(id)) = value.pointer_mut(path) {
                                zeroize::Zeroize::zeroize(id);
                            }
                        }
                        continue;
                    }
                    if matches!(
                        value["type"].as_str(),
                        Some("kernel:release:reviewed" | "kernel:release:confirmed")
                    ) {
                        self.continuity.receive_release(
                            &mut self.deck,
                            &value,
                            std::time::Instant::now(),
                        );
                        for path in ["/review/review_id", "/result/review_id"] {
                            if let Some(Value::String(id)) = value.pointer_mut(path) {
                                zeroize::Zeroize::zeroize(id);
                            }
                        }
                        continue;
                    }
                    if value["type"] == "kernel:accepted"
                        || value["type"] == "kernel:rejected"
                        || value["type"] == "chat:runtime"
                    {
                        let handled =
                            self.continuity
                                .receive(&self.deck, &value, std::time::Instant::now());
                        for path in ["/result/policy/recovery/proof", "/result/review/review_id"] {
                            if let Some(Value::String(token)) = value.pointer_mut(path) {
                                zeroize::Zeroize::zeroize(token);
                            }
                        }
                        if handled {
                            continue;
                        }
                    }
                    #[cfg(target_os = "macos")]
                    {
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
                            if let Some(Value::String(id)) = value.pointer_mut("/trace/review_id") {
                                zeroize::Zeroize::zeroize(id);
                            }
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
                                | "automation:worker:reviewed"
                                | "automation:worker:confirmed"
                                | "automation:error"
                        )
                    ) {
                        if !self.pinned {
                            self.tasks.receive(&value);
                        }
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
                    for cmd in self.receive_chat_frame(ctx, value) {
                        self.post(Some(cmd));
                    }
                    #[cfg(target_os = "macos")]
                    self.browser
                        .preferences
                        .sync_trace(&self.deck, std::time::Instant::now());
                    if let Some(key) = self.deck.applied.take() {
                        self.models.remember(&self.config.data, key);
                    }
                }
                Wire::Offline => {
                    #[cfg(target_os = "macos")]
                    self.startup_window.failed(ctx);
                    self.activity.offline(false);
                    self.leave_settings();
                    self.drop_recent();
                    self.windows.reset(&mut self.deck);
                    self.reviews.disconnect(&mut self.deck);
                    self.computer.disconnect(&mut self.deck);
                    self.settings.disconnect();
                    self.server = None;
                    if let Some(panel) = self.accounts.take() {
                        self.settings_receipts.hold_account(panel, self.deck.epoch);
                    }
                    self.tasks.offline();
                    self.attachments.managed = None;
                    self.attachments.managed_available = false;
                    #[cfg(any(target_os = "macos", windows))]
                    self.browser.disconnect();
                    self.trial_profile = false;
                    self.deck.offline();
                    self.menu = false
                }
                Wire::Failed(reason) => {
                    #[cfg(target_os = "macos")]
                    self.startup_window.failed(ctx);
                    self.activity.offline(true);
                    self.application_version = None;
                    self.leave_settings();
                    self.drop_recent();
                    self.windows.reset(&mut self.deck);
                    self.reviews.disconnect(&mut self.deck);
                    self.computer.disconnect(&mut self.deck);
                    self.settings.disconnect();
                    self.server = None;
                    if let Some(panel) = self.accounts.take() {
                        self.settings_receipts.hold_account(panel, self.deck.epoch);
                    }
                    self.tasks.offline();
                    self.attachments.managed = None;
                    self.attachments.managed_available = false;
                    #[cfg(any(target_os = "macos", windows))]
                    self.browser.disconnect();
                    self.failure = Some(reason);
                    self.trial_profile = false;
                    self.deck.offline();
                    self.menu = false
                }
            }
        }
        self.poll_settings_receipts(None);
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        if !self.pinned
            && let Some(command) = self.deck.managed_browser.retry(std::time::Instant::now())
        {
            self.post_managed_browser(command);
        }
        #[cfg(target_os = "macos")]
        {
            let owns_trace = self.trace_owner();
            let browser = &mut self.browser.preferences;
            if !owns_trace {
                browser.trace = None;
            }
            if !self.settings.browser_open() || (!owns_trace && browser.allow_next_trace) {
                browser.cancel_managed();
            }
            browser.sync(&self.deck, std::time::Instant::now());
            if let Some(message) = browser.notice.take() {
                self.deck.notice = message.into();
            }
            if browser.prompt().is_some() || browser.busy() || browser.trace.is_some() {
                ctx.request_repaint_after(Duration::from_millis(300));
            }
            self.speech.tick(&self.deck, std::time::Instant::now());
            self.tick_dictation(ctx);
            self.tick_reply(ctx);
            if let Some(panel) = self.settings.voice.as_mut()
                && (!self.settings.open
                    || !self.deck.speech_sample
                    || self.pinned
                    || self.trial_profile
                    || self.windows.contains(&self.deck.active)
                    || self.speech.can_stop()
                    || self.dictation.is_some())
            {
                panel.drop_sample();
            }
            if self.speech.can_stop() || self.speech.busy() {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }
        if self
            .settings
            .voice
            .as_mut()
            .is_some_and(|p| !p.tick(&self.deck, std::time::Instant::now()))
        {
            self.settings.voice = None;
        }
        if self
            .settings
            .mcp
            .as_mut()
            .is_some_and(|m| !m.tick(&self.deck, std::time::Instant::now()))
        {
            self.settings.mcp = None;
        }
        self.tick_server(ctx);
        self.tick_tools(ctx);
        self.finish_sidebar_detach(ctx);
        self.tick_footer(ctx);
        self.tick_continuity(ctx);
        self.bind_workbench();
        self.tick_console(ctx);
        if self.computer.waiting() {
            let cmd = self
                .computer
                .tick(&mut self.deck, std::time::Instant::now());
            self.post(cmd);
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        self.poll_windows(ctx);
        if self.windows.contains(&self.deck.active) {
            self.deck.suggestions.clear();
        }
        if self.pinned_panel != Some(turns::Control::Agents)
            && !self.showing_control(turns::Control::Agents)
        {
            self.deck.agents.clear();
        }
        if self.reviews.waiting() {
            let cmd = self.reviews.tick(&mut self.deck, std::time::Instant::now());
            self.post(cmd);
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        let cmd = self.tasks.tick(self.deck.epoch > 0);
        self.post(cmd);
        if self.tasks.busy() || self.tasks.review.is_some() {
            ctx.request_repaint_after(Duration::from_millis(400));
        }
        if self.deck.notebook.waiting() {
            ctx.request_repaint_after(Duration::from_millis(300));
        }
        let notebook = self
            .deck
            .tick_notebook(self.project_owner(), std::time::Instant::now());
        self.post(notebook);
        let cmd = self.deck.library.tick(self.deck.epoch > 0);
        self.post(cmd);
        if self.deck.library.searching()
            || self.deck.library.edit.as_ref().is_some_and(|e| e.busy())
        {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
        if self.deck.switching.is_some()
            || self.deck.setting.is_some()
            || self.deck.models_loading()
            || self.deck.agents.waiting()
            || self.deck.evidence.waiting()
            || self.deck.recovery.waiting()
            || self.deck.questions.waiting()
            || self
                .deck
                .chats
                .values()
                .any(|chat| chat.mutation.waiting() || chat.controls_waiting())
        {
            let command = self.deck.expire();
            self.post(command);
            ctx.request_repaint_after(Duration::from_millis(400));
        }
    }
    fn draft_had_focus(&self, ctx: &Context) -> bool {
        let draft = Id::unique(("draft", &self.deck.active));
        // Escape clears current focus in egui before the desktop sees it.
        ctx.memory(|m| m.has_focus(draft) || m.focused().is_none() && m.had_focus_last_frame(draft))
    }
    fn keyboard(&mut self, ctx: &Context, width: f32) {
        if ctx.input_mut(|i| take_key(i, Modifiers::COMMAND, Key::Q)) {
            self.request_exit(ctx);
            return;
        }
        if self.quit_active() {
            return;
        }
        #[cfg(target_os = "macos")]
        if self.trace_reviewing() {
            return;
        }
        if self.footer_ui.blocking() || self.voice_modal_active() || self.attachments.reviewing() {
            return;
        }
        if self.computer.pending.is_some()
            || self.reviews.pending.is_some()
            || self.deck.deletion.active()
            || self.deck.library.edit.is_some()
            || self.tasks.open
        {
            return;
        }
        if self.commands.is_some() {
            return;
        }
        if !self.dock.detached(Pane::Terminal) && self.terminal_keyboard(ctx) {
            return;
        }
        if ctx.input_mut(|i| take_key(i, Modifiers::COMMAND, Key::Comma)) {
            self.leave_settings();
            self.settings.toggle();
            self.menu = false;
            return;
        }
        if self.settings.open {
            return;
        }
        #[cfg(windows)]
        if !self.menu
            && self.web_open()
            && self.deck.ready()
            && self.dock.focus == Pane::Browser
            && self.dock.visible(Pane::Browser)
            && !self.dock.dragging()
            && !Popup::is_any_open(ctx)
            && self.browser.keyboard(ctx, &self.deck.active)
        {
            return;
        }
        if !self.menu && !Popup::is_any_open(ctx) && !self.dock.dragging() {
            if ctx.input_mut(|i| take_key(i, Modifiers::COMMAND, Key::K)) {
                self.open_commands(ctx);
                return;
            }
            if self.dock_keys(ctx) {
                return;
            }
            if ctx.input_mut(|i| take_key(i, Modifiers::CTRL, Key::Backtick)) {
                self.toggle_pane(Pane::Terminal);
                return;
            }
        }
        if ctx.input_mut(|i| take_key(i, Modifiers::COMMAND, Key::N)) {
            self.change(None)
        }
        if ctx.input_mut(|i| take_key(i, Modifiers::COMMAND | Modifiers::ALT, Key::B)) {
            self.toggle_right();
        } else if ctx.input_mut(|i| take_key(i, Modifiers::COMMAND, Key::B)) {
            self.toggle_list(width, false)
        }

        if ctx.input_mut(|i| take_key(i, Modifiers::NONE, Key::Escape)) {
            if self.footer_ui.dismiss_popup() || self.dock.cancel_drag() || Popup::is_any_open(ctx)
            {
                Popup::close_all(ctx);
                return;
            }
            if self.list_only {
                self.list_only = false;
                return;
            }
            if !self.menu && self.windows.escape_inline(ctx, self.deck.epoch) {
                return;
            }
            let draft_focus =
                self.draft_had_focus(ctx) && self.dock.visible(Pane::Chat) && !self.list_only;
            if (draft_focus || self.dock.focus == Pane::Chat && !self.windows.has_inline())
                && self.dismiss_composer(ctx)
            {
                return;
            }
            #[cfg(target_os = "macos")]
            if !self.menu
                && self.dock.focus == Pane::Browser
                && self.dock.visible(Pane::Browser)
                && self.browser.dismiss_controls(&self.deck.active, ctx)
            {
                return;
            }
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            if !self.menu && self.dock.visible(Pane::Files) && self.file_preview.take().is_some() {
                ctx.request_repaint();
                return;
            }
            if self.menu {
                self.menu = self.models.back()
            } else if matches!(
                self.deck.recovery.status(),
                Some(crate::deck::recovery::Status::Review(_))
            ) {
                self.deck.recovery.cancel();
            } else if self.console.confirming() {
                self.console.cancel();
            } else if self.continuity.release_preview().is_some() {
                let command =
                    self.continuity
                        .decide_release(&self.deck, false, std::time::Instant::now());
                self.post(command);
            } else if self.continuity.reviewing().is_some() || self.continuity.preview().is_some() {
                self.continuity.cancel();
            } else if self.tools.confirming() {
                self.tools.cancel();
            } else if draft_focus && self.deck.current().is_some_and(|c| c.pending.is_some()) {
                let cmd = self.deck.cancel();
                self.post(cmd);
            } else if self.dock.restore_zoom() {
                ctx.request_repaint();
            } else if !self.deck.library.query.is_empty() {
                self.deck.library.query.clear()
            } else if let Some(pane) = self.dock.dismissible() {
                self.toggle_pane(pane);
            } else if !self.windows.has_inline()
                && self.dock.visible(Pane::Chat)
                && self.deck.current().is_some_and(|c| c.pending.is_some())
            {
                let cmd = self.deck.cancel();
                self.post(cmd);
            }
        }
    }

    fn trial_banner(&self, ui: &Ui, left: Pos2, width: f32) -> f32 {
        if !self.trial_profile || self.deck.epoch == 0 {
            return left.y;
        }
        let bar = Rect::from_min_size(left, vec2(width, 24.));
        let painter = ui.painter();
        painter.rect_filled(bar, 0., Color32::from_rgb(36, 33, 26));
        painter.hline(
            bar.x_range(),
            bar.bottom(),
            (1., Color32::from_rgb(81, 70, 47)),
        );
        fit(
            painter,
            bar.shrink2(vec2(12., 0.)),
            "Trial profile · Background jobs paused",
            12.,
            Color32::from_rgb(240, 212, 151),
        );
        bar.bottom()
    }

    fn context_usage(&self, detail: &mut Ui) {
        if let Some(chat) = self.deck.current() {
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
                replies::transcript::details(detail, input);
                detail.weak("Each model request can include different tool results. Usage can drop between turns.");
            } else {
                detail.label("No input usage reported yet.");
            }
            if let Some(projected) = usage.projection {
                detail.add_space(6.);
                detail.weak("Estimated next request");
                detail.label(format!("{} tokens", token_count(projected)));
            }
            if self.deck.recovery.native
                && self.deck.epoch != 0
                && self.deck.switching.is_none()
                && !self.windows.contains(&self.deck.active)
                && chat.loaded
            {
                budget::section(detail, &chat.budget);
            }
        }
    }

    fn usage_actions(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            let refresh = ui.add_enabled(
                self.can_refresh_chat(),
                Button::new("Refresh usage").small(),
            );
            self.manager.watch("Refresh usage", &refresh);
            if refresh.clicked() {
                for cmd in self.deck.refresh_usage() {
                    self.post(Some(cmd));
                }
            }
            if self.can_open_control(turns::Control::Tools) {
                let tools = ui.small_button("Tools").on_hover_text("Open tool catalog");
                self.manager.watch("Context tools", &tools);
                if tools.clicked() {
                    self.open_control(turns::Control::Tools);
                }
                let python = ui
                    .add_enabled(self.deck.ready(), Button::new("Python").small())
                    .on_hover_text("Manage kernels");
                self.manager.watch("Context Python", &python);
                if python.clicked() {
                    self.footer_ui.open_kernels();
                }
            }
        });
    }

    fn conversation(&mut self, ui: &mut Ui, r: Rect, owns_keys: bool) {
        if self.window_placeholder(ui, r) {
            return;
        }
        let rect = r.shrink2(vec2(16., 0.));
        let w = rect.width().min(760.);
        self.attachment_input(ui, r);
        let files_height = if self
            .deck
            .current()
            .is_some_and(|c| !c.files.is_empty() || !c.mentions.is_empty())
        {
            56.
        } else {
            0.
        };
        let box_rect = self.composer_bounds(ui, rect, w, files_height);
        let active = self.deck.active.clone();
        let mut top = box_rect.top() - 10.;
        #[cfg(target_os = "macos")]
        {
            top = self.browser_choice(ui, box_rect, top);
            top = self.browser_status(ui, box_rect, top, rect.top());
        }
        top = self.rejected_strip(ui, box_rect, top, rect.top());
        if !self.pinned {
            top = self.recovery_strip(ui, box_rect, top, rect.top());
        } else if self.deck.recovery.status().is_some() {
            top -= 32.;
            fit(
                ui.painter(),
                Rect::from_min_size(pos2(box_rect.left(), top), vec2(w, 32.)),
                "Dock this chat to review its reply status.",
                13.,
                MUTED,
            );
        }
        top = self.provider_offer(ui, box_rect, top, rect.top());
        let history_error = self.deck.history_error();
        let deletion = self.deck.deletion.warning();
        let notice = self
            .failure
            .as_deref()
            .or(deletion)
            .or(history_error)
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
        let project = self.deck.project_shortcut(self.project_owner(), notice);
        if let Some(text) = notice.or(project.map(|_| crate::library::project::FOLDER_INSTRUCTION))
        {
            let copy = notice_text(ui.painter(), text, w);
            let height = (copy.size().y + 14.).max(31.);
            let line =
                Rect::from_min_size(pos2(box_rect.left(), top + 3. - height), vec2(w, height));
            ui.painter().rect_filled(line, 0., Color32::from_gray(26));
            let message = Rect::from_min_max(line.min + vec2(10., 0.), line.max - vec2(80., 0.));
            if copy.elided {
                ui.interact(
                    message,
                    Id::unique(("composer notice", &active)),
                    Sense::hover(),
                )
                .on_hover_text(text);
            }
            ui.painter().galley(
                message.left_center() - vec2(0., copy.size().y * 0.5),
                copy,
                PAPER,
            );
            top = line.top() - 6.;
            let retry = self.failure.is_some();
            let refresh_chats = !retry && deletion.is_some();
            let reload = !retry && !refresh_chats && history_error.is_some();
            if retry || (self.deck.epoch != 0 && (!reload || self.deck.switching.is_none())) {
                let action =
                    Rect::from_center_size(line.right_center() - vec2(39., 0.), vec2(68., 23.));
                if ui
                    .put(
                        action,
                        Button::new(if retry {
                            "Retry"
                        } else if refresh_chats {
                            "Refresh"
                        } else if reload {
                            "Reload"
                        } else if project.is_some() {
                            "Folder…"
                        } else {
                            "Dismiss"
                        })
                        .small(),
                    )
                    .clicked()
                {
                    if refresh_chats {
                        let cmd = self.deck.deletion.refresh();
                        self.post(cmd);
                    } else if reload {
                        self.post(self.deck.reload_history());
                    } else if let Some(item) = project {
                        self.deck.library.edit = Some(crate::library::Edit::new(item));
                        self.manager.focus_path = true;
                        self.menu = false;
                    } else {
                        if retry {
                            Link::retry(
                                &mut self.link,
                                &mut self.failure,
                                self.config.clone(),
                                ui.ctx().clone(),
                            );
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
        }
        top = self.turn_strip(ui, box_rect, top);
        let (top, draft_example) = self.example_strip(ui, box_rect, top, rect.top());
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
        let content = self.history_bar(ui, content);
        #[cfg(target_os = "macos")]
        let can_play = self.manual_reply.is_none() && self.can_play_reply();
        #[cfg(target_os = "macos")]
        let mut requested_reply = None;
        let can_review = self.evidence_review_available();
        let mut evidence =
            replies::evidence::Rail::new(&self.deck, can_review, self.evidence_recent_available());
        let older = self.deck.earlier_lines();
        let waiting = if self.reviews.pending.is_some() || self.computer.pending.is_some() {
            Some("Waiting for approval")
        } else if self.deck.questions.pending(&active) {
            Some("Waiting for your answer")
        } else if self.browser_waiting() {
            Some("Waiting for your browser choice…")
        } else {
            None
        };
        if let Some(window) = self.deck.match_window() {
            history::show_match(ui, content, window);
        } else if let Some(chat) = self.deck.current()
            && (!chat.lines.is_empty() || chat.pending.is_some() || older.is_some())
        {
            let page = older.map(|(_, start)| start);
            let lines = older.map_or(chat.lines.as_slice(), |(rows, _)| rows);
            let mut surface = sub(ui, content, ("messages", &active, self.deck.epoch, page));
            let mut body = content;
            let mut nav = replies::transcript::Navigator::prepare(
                &mut surface,
                &mut body,
                lines,
                chat.pending.as_ref(),
                owns_keys && self.transcript_keys(ui),
            );
            let mut area = sub(&mut surface, body, "body");
            let thread = ScrollArea::vertical().animated(false);
            let thread = if let Some((_, start)) = older {
                thread.id_salt(("earlier", &active, start))
            } else {
                thread.id_salt(("thread", &active))
            };
            let output = thread
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show(&mut area, |ui| {
                    let width = ui.available_width().min(760.);
                    let left = (ui.available_width() - width) * 0.5;
                    ui.add_space(15.);
                    ui.horizontal_top(|ui| {
                        ui.add_space(left.max(0.));
                        ui.vertical(|ui| {
                            ui.set_width(width);
                            let mut number = 0;
                            for (index, line) in lines.iter().enumerate() {
                                if line.user {
                                    number += 1;
                                    nav.prompt(ui, index);
                                }
                                if line.omitted {
                                    ui.weak(if line.user {
                                        "You · Message too large for this view."
                                    } else {
                                        "Assistant · Message too large for this view."
                                    });
                                    ui.add_space(12.);
                                    continue;
                                }
                                replies::transcript::label(ui, line.user, number, Some(&line.meta));
                                if !line.steps.is_empty() {
                                    ui.push_id(("activity", index), |ui| {
                                        replies::run::activity(
                                            ui,
                                            &line.steps,
                                            false,
                                            &mut self.manager,
                                        );
                                    });
                                }
                                attachments::chips(ui, &line.chips, width, line.text.is_empty());
                                if line.user {
                                    replies::prompt(ui, &line.text, width);
                                } else {
                                    replies::show(ui, (&active, page, index), &line.text, false);
                                    evidence.answer(ui, line, index);
                                    #[cfg(target_os = "macos")]
                                    if can_play
                                        && line.speech_node.is_some()
                                        && ui
                                            .small_button("Play reply…")
                                            .on_hover_text(
                                                "Review the saved text and voice before playing",
                                            )
                                            .clicked()
                                    {
                                        requested_reply = Some(index);
                                    }
                                }
                            }
                            if let Some(turn) = &chat.pending {
                                nav.prompt(ui, lines.len());
                                replies::transcript::label(ui, true, number + 1, None);
                                attachments::chips(
                                    ui,
                                    &turn.chips,
                                    width,
                                    turn.display_text().is_empty(),
                                );
                                replies::prompt(ui, turn.display_text(), width);
                                replies::transcript::label(ui, false, number + 1, None);
                                if !turn.steps.is_empty() {
                                    ui.push_id(("active-tools", &turn.run), |ui| {
                                        replies::run::activity(
                                            ui,
                                            &turn.steps,
                                            true,
                                            &mut self.manager,
                                        );
                                    });
                                }
                                replies::show(
                                    ui,
                                    (&active, &turn.ticket, &turn.run),
                                    &turn.reply,
                                    true,
                                );
                                replies::run::status(ui, turn, chat.controls.pause, waiting);
                            }
                            evidence.footer(ui);
                            ui.add_space(10.);
                            nav.end(ui);
                        });
                    });
                });
            nav.finish(&surface, &output);
        } else {
            settings::welcome_scene(
                ui,
                Rect::from_min_max(r.min, pos2(r.right(), top)),
                &self.logo,
                self.deck.current().is_some_and(|c| !c.draft.is_empty()),
                &self.deck.active,
            );
        }
        if let Some(intent) = evidence.intent {
            self.evidence_intent(ui.ctx(), intent);
            ui.ctx().request_repaint();
        }
        #[cfg(target_os = "macos")]
        if let Some(index) = requested_reply {
            self.begin_reply(index);
        }
        self.render_composer(ui, box_rect, files_height);
        if draft_example {
            self.insert_example(ui.ctx());
        }
    }
}

impl eframe::App for Desktop {
    #[cfg(feature = "smoke")]
    fn raw_input_hook(&mut self, _ctx: &Context, input: &mut RawInput) {
        if let Some(smoke) = self.smoke.as_mut() {
            if std::env::var_os("VARIANT1_NATIVE_DOCK").is_some()
                || std::env::var_os("VARIANT1_NATIVE_DICTATION").is_some()
                || std::env::var_os("VARIANT1_NATIVE_WINDOWS").is_some()
                || std::env::var_os("VARIANT1_NATIVE_CHAT_ACTIONS").is_some()
                || std::env::var_os("VARIANT1_NATIVE_WINDOWS_BROWSER").is_some()
            {
                input.focused = true;
            }
            smoke.add_drops(input);
            input.events.append(&mut smoke.input);
        }
    }
    fn logic(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.apply_appearance(ctx);
        #[cfg(target_os = "macos")]
        self.startup_window.first_frame(ctx);
        if let Some(focus) = self.focus_request.as_mut()
            && let Err(message) = focus.poll(ctx)
        {
            self.focus_request = None;
            self.deck.notice = message.into();
        }
        #[cfg(feature = "smoke")]
        if let Some(smoke) = self.smoke.as_mut() {
            smoke.frames.logic(ctx);
        }
        self.observe_exit(ctx);
        self.tick(ctx);
        self.settle_exit(ctx);
    }
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        #[cfg(feature = "smoke")]
        if let Some(smoke) = self.smoke.as_mut() {
            smoke.frames.ui(&ctx);
        }
        #[cfg(feature = "smoke")]
        self.manager.targets.clear();
        let r = ui.max_rect();
        self.dock.set_viewport(r.width());
        self.bind_workbench();
        #[cfg(target_os = "macos")]
        if self.browser.prepare(&ctx, _frame, &self.deck) {
            self.dock.reveal(Pane::Browser);
            self.list_only = false;
        }
        self.attachments.poll(&mut self.deck);
        if !self.commands_available() {
            self.commands = None;
        }
        self.keyboard(&ctx, r.width());
        let reviewing = self.reviews.pending.is_some() || self.computer.pending.is_some();
        #[cfg(target_os = "macos")]
        let reviewing = reviewing || self.trace_reviewing();
        let quitting = self.quit_active();
        if reviewing
            || self.commands.is_some()
            || quitting
            || self.voice_modal_active()
            || self.attachments.reviewing()
            || self.footer_ui.blocking()
        {
            self.menu = false;
            ui.disable();
        }
        let drawer = self.compact(r.width());
        if !drawer {
            self.list_only = false;
        }
        let w = if !drawer && self.sidebar {
            self.history_width(r.width())
        } else {
            0.
        };
        let top = Rect::from_min_size(r.min, vec2(r.width(), 36.));
        let foot = Rect::from_min_size(r.left_bottom() - vec2(0., 25.), vec2(r.width(), 25.));
        ui.painter().rect_filled(r, 0., INK);
        #[cfg(not(target_os = "macos"))]
        let body_top = top.bottom();
        #[cfg(target_os = "macos")]
        let body_top = self.trace_bar(ui, top);
        let body_top = self.trial_banner(ui, pos2(r.left(), body_top), r.width());
        let mid = Rect::from_min_max(pos2(r.left() + w, body_top), foot.right_top());
        if w > 0. {
            let side = Rect::from_min_max(pos2(r.left(), body_top), mid.left_bottom());
            ui.painter().rect_filled(
                Rect::from_min_max(r.min, pos2(side.right(), top.bottom())),
                0.,
                PANEL,
            );
            ui.painter().rect_filled(side, 0., PANEL);
            ui.painter().vline(side.right(), side.y_range(), (1., EDGE));
            self.history(ui, side);
            if !self.list_only
                && !self.dock.dragging()
                && !self.settings.open
                && !self.tasks.open
                && !self.menu
            {
                self.history_resize(ui, side);
            }
        }
        let _header_menu = self.top(ui, top);
        let _browser = if self.list_only {
            let mut behind = sub(ui, mid, "behind history");
            behind.disable();
            self.docked(&mut behind, mid, true);
            self.history_drawer(ui, mid);
            None
        } else {
            self.docked(
                ui,
                mid,
                reviewing || quitting || self.attachments.reviewing(),
            )
        };
        self.footer(ui, foot);
        #[cfg(any(target_os = "macos", windows))]
        {
            if let Some(bounds) = _browser {
                let covered = reviewing
                    || self.commands.is_some()
                    || self.dock.dragging()
                    || self.voice_modal_active()
                    || quitting
                    || self.settings.open
                    || self.tasks.open
                    || self.menu
                    || self.footer_ui.covers(bounds)
                    || _header_menu
                    || self.deck.switching.is_some()
                    || self.deck.library.edit.is_some()
                    || self.deck.deletion.active();
                #[cfg(target_os = "macos")]
                let covered = covered || self.hide_for_image() || menu_overlaps_page(&ctx, bounds);
                #[cfg(windows)]
                let covered = covered
                    || !self.web_open()
                    || !self.deck.ready()
                    || self.attachments.reviewing()
                    || Popup::is_any_open(&ctx);
                #[cfg(target_os = "macos")]
                {
                    self.browser.set_expanded(self.browser_expanded());
                    self.browser.capture_available = !covered && self.capture_available();
                }
                self.browser
                    .panel(ui, _frame, bounds, &self.deck.active, covered);
                #[cfg(target_os = "macos")]
                self.browser_actions(&ctx, covered || !ui.is_enabled(), false);
            } else if !self.dock.detached(Pane::Browser) {
                self.browser.hide();
            }
        }
        self.show_panel_windows(
            &ctx,
            _frame,
            !ui.is_enabled()
                || self.settings.open
                || self.tasks.open
                || self.menu
                || self.deck.switching.is_some()
                || self.deck.library.edit.is_some()
                || self.deck.deletion.active()
                || self.list_only
                || self.dock.dragging(),
        );
        #[cfg(target_os = "macos")]
        for reply in self.browser.finish(&ctx) {
            self.post(Some(reply));
        }
        self.dock.paint_guide(&ctx);
        if quitting {
            self.exit_dialog(&ctx);
        }
        if !reviewing && !quitting {
            self.manage_chat(&ctx);
            self.automations(&ctx);
            self.preferences(&ctx);
        }
        if !quitting {
            #[cfg(target_os = "macos")]
            self.dictation_modal(&ctx);
            #[cfg(target_os = "macos")]
            self.reply_modal(&ctx);
            #[cfg(target_os = "macos")]
            self.tab_image_modal(&ctx, reviewing);
            self.managed_modal(&ctx, reviewing);
            #[cfg(any(windows, target_os = "linux", test))]
            self.attachment_modal(&ctx, reviewing);
            self.mention_modal(&ctx, reviewing);
            self.sync_accounts(&ctx, !reviewing);
            self.review_patch(&ctx);
            self.review_computer(&ctx);
            #[cfg(target_os = "macos")]
            self.review_trace(&ctx);
        }
        let blocked =
            reviewing || quitting || self.voice_modal_active() || self.attachments.reviewing();
        self.footer_surfaces(&ctx, blocked);
        if !quitting && !reviewing {
            self.command_palette(&ctx);
        }
        self.show_windows(&ctx);
        #[cfg(feature = "smoke")]
        if let Some(mut smoke) = self.smoke.take() {
            smoke.tick(self, &ctx);
            self.smoke = Some(smoke);
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn notices_wrap_without_covering_the_dismiss_button() {
        let ctx = super::Context::default();
        let mut output = ctx.run_ui(Default::default(), |ui| {
            for width in [300., 480., 760.] {
                let action = super::notice_text(ui.painter(), "This conversation could not be safely shortened for the selected model. Keep the current model or choose one with a larger context window.", width);
                assert!(!action.elided);
                assert!(action.size().x <= width - 90. + 1.);
                for hint in [
                    crate::deck::turns::LEGACY_SAVE,
                    crate::deck::turns::LEGACY_RESUME,
                ] {
                    let copy = super::notice_text(ui.painter(), hint, width);
                    assert!(!copy.elided && copy.size().x <= width - 90. + 1.);
                }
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
}

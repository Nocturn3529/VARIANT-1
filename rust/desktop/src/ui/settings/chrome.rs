use super::*;

impl Page {
    pub(super) fn summary(self) -> &'static str {
        match self {
            Self::General => "Choose how VARIANT-1 looks and starts.",
            Self::Guide => {
                "Connect a provider or run a model locally, then choose a model for your chat."
            }
            Self::External => "Manage the context available to this conversation.",
            Self::Usage => "Review model requests, tokens and estimated costs.",
            Self::Diagnostics => "Check the connections and services used by this desktop.",
            Self::Accounts => {
                "Manage provider sign-ins, API keys and custom endpoints across chats."
            }
            Self::Local => "Find, load and manage models on this computer.",
            Self::Server => "Connect to a model server you already run.",
            Self::Recipes => "Save and launch local model configurations for this profile.",
            Self::Routing => "Choose how to recover when a model becomes unavailable.",
            Self::Voice => "Choose how VARIANT-1 listens and speaks across your chats.",
            #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
            Self::Browser => "Manage browser access and preferences for this chat.",
            Self::Mcp => "Connect external tools through the Model Context Protocol.",
            Self::Plugins => "Manage installed extensions and review pending changes.",
            Self::WebSearch => "Choose a search provider for all chats in this profile.",
            Self::ServiceKeys => "Manage credentials for the services your tools use.",
            Self::Peers => "Manage connections and exchange messages with other chats.",
            Self::Messaging => "Connect messaging services and manage access.",
            Self::Control => "Review desktop access and control permissions.",
            Self::About => "Version, updates and local storage for this installation.",
        }
    }
}

pub(super) fn bounds(screen: Vec2) -> Vec2 {
    vec2(
        (screen.x - if screen.x < 700. { 16. } else { 48. }).clamp(280., 984.),
        (screen.y - if screen.y < 540. { 16. } else { 48. }).clamp(260., 736.),
    )
}

impl Desktop {
    pub(super) fn settings_header(&mut self, ui: &mut Ui, allow_logs: bool, current: Page) -> bool {
        let search = self.settings.find.is_some();
        let logs = self.settings.live_logs;
        let title = if logs {
            "Live Logs"
        } else if search {
            "Find in Settings"
        } else {
            current.name()
        };
        let tight = ui.available_height() < 330.;
        let (_, rect) =
            ui.allocate_space(vec2(ui.available_width(), if tight { 28. } else { 34. }));
        let mut at = rect.right_center() - vec2(14., 0.);
        let mut icon = |ui: &mut Ui, name: &str, glyph: Icon| {
            let hit = tool(
                ui,
                name,
                Rect::from_center_size(at, vec2(28., 28.)),
                glyph,
                false,
            );
            at.x -= 32.;
            hit
        };
        let close = icon(ui, "Close settings", Icon::Close);
        self.manager.watch("Close settings", &close);
        if !logs {
            let enabled = !self.settings.editing() && !self.settings.saving();
            if ui
                .add_enabled_ui(enabled, |ui| {
                    icon(
                        ui,
                        if search {
                            "Done"
                        } else if cfg!(target_os = "macos") {
                            "Find in Settings  ⌘F"
                        } else {
                            "Find in Settings  Ctrl+F"
                        },
                        if search { Icon::Check } else { Icon::Search },
                    )
                })
                .inner
                .on_disabled_hover_text("Finish editing or saving before searching Settings.")
                .clicked()
            {
                self.settings.find = (!search).then(String::new);
            }
        }
        if allow_logs && !search {
            let label = if logs { "Back" } else { "Live Logs" };
            let button = icon(ui, label, if logs { Icon::ChevronDown } else { Icon::Log });
            self.manager.watch(label, &button);
            if button.clicked() {
                self.settings.live_logs = !logs;
            }
        }
        if self.settings_receipts.pending() {
            ui.put(Rect::from_center_size(at, vec2(18., 18.)), Spinner::new())
                .on_hover_text("Waiting for a settings change to be confirmed.");
            at.x -= 26.;
        }
        fit_font(
            ui.painter(),
            Rect::from_min_max(rect.min, pos2(at.x + 9., rect.bottom())),
            title,
            forms::strong(
                ui,
                if rect.width() < 340. {
                    18.
                } else if tight {
                    21.
                } else {
                    25.
                },
            ),
            PAPER,
        );
        if !logs && !search && !tight {
            ui.add(
                Label::new(
                    RichText::new(current.summary())
                        .size(13.)
                        .color(Color32::from_gray(170)),
                )
                .wrap(),
            );
        }
        let latest = &self.settings_receipts.latest;
        if !latest.is_empty() && latest == &self.deck.notice {
            ui.add(Label::new(RichText::new(latest).color(PAPER)).truncate())
                .on_hover_text(latest.as_str());
        }
        ui.add_space(if tight { 0. } else { 4. });
        ui.separator();
        ui.add_space(if tight { 0. } else { 4. });
        close.clicked()
    }
}

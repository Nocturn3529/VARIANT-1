use super::*;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Page {
    General,
    Guide,
    Diagnostics,
    Usage,
    External,
    Accounts,
    Local,
    Server,
    Recipes,
    Routing,
    Voice,
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    Browser,
    Mcp,
    Plugins,
    WebSearch,
    ServiceKeys,
    Peers,
    Messaging,
    Control,
}

const GROUPS: &[(&str, &[Page])] = &[
    (
        "Workspace",
        &[
            Page::General,
            Page::Guide,
            Page::External,
            Page::Usage,
            Page::Diagnostics,
        ],
    ),
    (
        "Models",
        &[
            Page::Accounts,
            Page::Local,
            Page::Server,
            Page::Recipes,
            Page::Routing,
        ],
    ),
    (
        "Tools",
        &[
            Page::Voice,
            #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
            Page::Browser,
            Page::Mcp,
            Page::Plugins,
            Page::WebSearch,
            Page::ServiceKeys,
            Page::Peers,
            Page::Messaging,
            Page::Control,
        ],
    ),
];

impl Page {
    fn name(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Guide => "Get started",
            Self::Diagnostics => "Diagnostics",
            Self::Usage => "Usage",
            Self::External => "External context",
            Self::Accounts => "Accounts",
            Self::Local => "Local models",
            Self::Server => "Existing server",
            Self::Recipes => "Recipes",
            Self::Routing => "Provider recovery",
            Self::Voice => "Voice",
            #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
            Self::Browser => "Browser",
            Self::Mcp => "MCP",
            Self::Plugins => "Plugins",
            Self::WebSearch => "Web search",
            Self::ServiceKeys => "Service keys",
            Self::Peers => "Peers",
            Self::Messaging => "Messaging",
            Self::Control => "Desktop control",
        }
    }

    fn target(self) -> &'static str {
        match self {
            Self::Accounts => "Account settings",
            Self::Voice => "Voice settings",
            #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
            Self::Browser => "Browser settings",
            Self::Mcp => "MCP settings",
            _ => self.name(),
        }
    }

    pub(super) fn visible(self, native: bool) -> bool {
        native || matches!(self, Self::General | Self::Control)
    }

    pub(super) fn enabled(self, deck: &Deck) -> bool {
        match self {
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            Self::Browser => {
                deck.managed_browser.ready() && deck.ready() && deck.history_error().is_none()
            }
            Self::WebSearch => {
                deck.web_search_choices && deck.epoch > 0 && deck.switching.is_none()
            }
            Self::ServiceKeys => deck.service_key_review && deck.ready(),
            Self::Usage => {
                deck.usage_summary
                    && deck.ready()
                    && deck.current().is_some_and(|chat| !chat.history_unavailable)
            }
            Self::Plugins => (deck.plugin_review || deck.plugin_queue) && deck.ready(),
            Self::Voice
            | Self::Mcp
            | Self::Peers
            | Self::Server
            | Self::Routing
            | Self::External => deck.ready(),
            Self::Accounts | Self::Local | Self::Recipes | Self::Messaging | Self::Diagnostics => {
                deck.epoch > 0
            }
            _ => true,
        }
    }
}

impl Settings {
    pub(super) fn page(&self) -> Page {
        if self.control.is_some() {
            return Page::Control;
        }
        if self.diagnostics.is_some() {
            return Page::Diagnostics;
        }
        if self.external.is_some() {
            return Page::External;
        }
        if self.usage.is_some() {
            return Page::Usage;
        }
        if self.search.is_some() {
            return Page::WebSearch;
        }
        if self.service_keys.is_some() {
            return Page::ServiceKeys;
        }
        if self.routing.is_some() {
            return Page::Routing;
        }
        if self.plugins.is_some() {
            return Page::Plugins;
        }
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        if self.browser {
            return Page::Browser;
        }
        if self.server {
            Page::Server
        } else if self.messaging.is_some() {
            Page::Messaging
        } else if self.peers.is_some() {
            Page::Peers
        } else if self.mcp.is_some() {
            Page::Mcp
        } else if self.accounts {
            Page::Accounts
        } else if self.local.is_some() {
            Page::Local
        } else if self.recipes.is_some() {
            Page::Recipes
        } else if self.voice.is_some() {
            Page::Voice
        } else if self.guide {
            Page::Guide
        } else {
            Page::General
        }
    }
}

pub(super) fn sections(
    ui: &mut Ui,
    current: Page,
    native: bool,
    owned: bool,
    deck: &Deck,
    manager: &mut sidebar::Manager,
) -> (Rect, Option<Page>) {
    let bounds = ui.available_rect_before_wrap();
    let compact = bounds.width() < 650. || bounds.height() < 364.;
    let show_keys = native && owned && deck.service_key_review;
    let dense = !compact && native && owned;
    let height = if dense {
        22. - u8::from(deck.plugin_review || deck.plugin_queue) as f32
            - u8::from(deck.usage_summary) as f32
    } else {
        27.
    };
    let mut next = None;
    let mut list = |ui: &mut Ui| {
        ui.spacing_mut().item_spacing.y = if dense { 1. } else { 2. };
        if dense {
            ui.spacing_mut().button_padding.y = 1.;
            ui.spacing_mut().interact_size.y = height;
        }
        for &(group, pages) in GROUPS {
            if !pages.iter().any(|p| p.visible(native)) {
                continue;
            }
            if group != GROUPS[0].0 {
                ui.add_space(if dense { 6. } else { 10. });
            }
            ui.label(
                RichText::new(group.to_ascii_uppercase())
                    .size(10.5)
                    .color(MUTED),
            );
            ui.add_space(2.);
            for &page in pages.iter().filter(|p| p.visible(native)) {
                #[cfg(any(target_os = "windows", target_os = "linux"))]
                if page == Page::Browser && (!owned || !deck.managed_browser.ready()) {
                    continue;
                }
                if page == Page::WebSearch && (!owned || !deck.web_search_choices) {
                    continue;
                }
                if (page == Page::ServiceKeys && !show_keys)
                    || (page == Page::Usage && (!owned || !deck.usage_summary))
                    || (matches!(page, Page::Routing | Page::External) && !owned)
                    || (page == Page::Plugins
                        && !(owned && (deck.plugin_review || deck.plugin_queue)))
                {
                    continue;
                }
                let selected = page == current;
                let mut button = Button::new((
                    RichText::new(page.name()).size(if dense { 12. } else { 12.5 }),
                    Atom::grow(),
                ))
                .min_size(vec2(ui.available_width(), height))
                .frame_when_inactive(selected);
                if selected {
                    button = button.fill(Color32::from_gray(40)).stroke(Stroke::NONE);
                }
                let response = ui
                    .add_enabled(
                        page.enabled(deck)
                            && (owned
                                || !matches!(
                                    page,
                                    Page::Peers
                                        | Page::Local
                                        | Page::Server
                                        | Page::Messaging
                                        | Page::Diagnostics
                                )),
                        button,
                    )
                    .on_hover_cursor(CursorIcon::PointingHand);
                if selected {
                    let bar = Rect::from_center_size(
                        response.rect.left_center() + vec2(1., 0.),
                        vec2(2., 15.),
                    );
                    ui.painter().rect_filled(bar, 0., GREEN);
                }
                manager.watch(page.target(), &response);
                if response.clicked() {
                    if compact {
                        ui.close();
                    }
                    if !selected {
                        next = Some(page);
                    }
                }
            }
        }
    };
    if compact {
        let button = ComboBox::from_id_salt("settings section")
            .width(bounds.width())
            .selected_text(current.name())
            .show_ui(ui, list)
            .response;
        manager.watch("Settings section", &button);
        (
            Rect::from_min_max(
                bounds.min + vec2(0., button.rect.height() + 12.),
                bounds.max,
            ),
            next,
        )
    } else {
        let x = bounds.left() + 163.;
        let mut nav = sub(
            ui,
            Rect::from_min_max(bounds.min, pos2(x - 14., bounds.bottom())),
            "settings sections",
        );
        ScrollArea::vertical()
            .id_salt("settings groups")
            .show(&mut nav, &mut list);
        ui.painter().vline(x, bounds.y_range(), (1., EDGE));
        (
            Rect::from_min_max(pos2(x + 18., bounds.top()), bounds.max),
            next,
        )
    }
}

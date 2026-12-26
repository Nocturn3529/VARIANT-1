use super::*;
pub(super) mod find;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::ui) enum Page {
    General,
    About,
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

pub(in crate::ui) const GROUPS: &[(&str, &[Page])] = &[
    ("Workspace", &[Page::General, Page::Guide]),
    (
        "Models",
        &[
            Page::Accounts,
            Page::Local,
            Page::Server,
            Page::Routing,
            Page::Recipes,
        ],
    ),
    (
        "Tools",
        &[
            Page::ServiceKeys,
            Page::WebSearch,
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            Page::Browser,
            Page::Control,
            Page::Voice,
            Page::Messaging,
            Page::Peers,
            Page::Plugins,
            Page::Mcp,
            Page::External,
        ],
    ),
    (
        "Application",
        &[Page::Usage, Page::Diagnostics, Page::About],
    ),
];

impl Page {
    pub(in crate::ui) fn name(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::About => "About",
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

    fn listed(self, deck: &Deck, owned: bool) -> bool {
        match self {
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            Self::Browser => owned && deck.managed_browser.ready(),
            Self::WebSearch => owned && deck.web_search_choices,
            Self::ServiceKeys => owned && deck.service_key_review,
            Self::Usage => owned && deck.usage_summary,
            Self::Routing | Self::External => owned,
            Self::Plugins => owned && (deck.plugin_review || deck.plugin_queue),
            _ => true,
        }
    }

    pub(in crate::ui) fn available(self, deck: &Deck, owned: bool) -> bool {
        self.listed(deck, owned)
            && self.enabled(deck)
            && (owned
                || !matches!(
                    self,
                    Self::Peers | Self::Local | Self::Server | Self::Messaging | Self::Diagnostics
                ))
    }

    pub(in crate::ui) fn enabled(self, deck: &Deck) -> bool {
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
        if self.external.is_some() || self.external_switch.is_some() {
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
        } else if self.about_open {
            Page::About
        } else if self.guide {
            Page::Guide
        } else {
            Page::General
        }
    }
}

/// Keep the complete index visible on typical laptop screens. On short screens
/// drop the group captions first, then allow scrolling instead of shrinking type.
struct Rail {
    title: f32,
    group: f32,
    row: f32,
    captions: bool,
}

impl Rail {
    fn fit(height: f32, count: usize, menu: bool) -> Self {
        if menu {
            return Self {
                title: 0.,
                group: 24.,
                row: 30.,
                captions: true,
            };
        }
        let title = if height < 550. { 40. } else { 56. };
        let captions = height >= title + GROUPS.len() as f32 * 22. + count as f32 * 21. + 8.;
        let group = if captions {
            if height < 645. { 22. } else { 26. }
        } else {
            7.
        };
        let body = height - title - group * GROUPS.len() as f32 - 8.;
        let row = (body / count.max(1) as f32).floor().clamp(20., 32.);
        Self {
            title,
            group,
            row,
            captions,
        }
    }
}

pub(super) fn sections(
    ui: &mut Ui,
    current: Page,
    owned: bool,
    deck: &Deck,
    manager: &mut sidebar::Manager,
) -> (Rect, Option<Page>) {
    let bounds = ui.available_rect_before_wrap();
    let menu = bounds.width() < 650. || bounds.height() < 364.;
    let count = GROUPS
        .iter()
        .flat_map(|(_, p)| *p)
        .filter(|p| p.listed(deck, owned))
        .count();
    let layout = Rail::fit(bounds.height(), count, menu);
    let mut next = None;
    let list = |ui: &mut Ui| {
        let width = ui.available_width();
        let start = ui.next_widget_position();
        let mut y = start.y;
        for &(group, pages) in GROUPS {
            let p = ui.painter();
            if layout.captions {
                p.text(
                    pos2(start.x + 16., y + layout.group * 0.52),
                    Align2::LEFT_CENTER,
                    group.to_uppercase(),
                    FontId::monospace(11.),
                    MUTED,
                );
            } else if group != GROUPS[0].0 {
                p.hline(
                    start.x + 16. ..=start.x + width - 16.,
                    y + layout.group / 2.,
                    (1., EDGE),
                );
            }
            y += layout.group;
            for &page in pages {
                if !page.listed(deck, owned) {
                    continue;
                }
                let rect = Rect::from_min_size(pos2(start.x, y), vec2(width, layout.row));
                y += layout.row;
                let active = page == current;
                let enabled = page.available(deck, owned);
                let response = ui.interact(
                    rect,
                    ui.make_persistent_id(("section", page)),
                    if enabled {
                        Sense::click()
                    } else {
                        Sense::hover()
                    },
                );
                let hover = enabled && (response.hovered() || response.has_focus());
                if active || hover {
                    p.rect_filled(rect, 0., Color32::from_gray(if active { 35 } else { 26 }));
                }
                if response.has_focus() {
                    p.rect_stroke(rect.shrink(1.), 0., (1., MUTED), StrokeKind::Inside);
                }
                let color = match (enabled, active || hover) {
                    (false, _) => Color32::from_gray(126),
                    (_, true) => PAPER,
                    _ => SECONDARY,
                };
                let at = rect.left_center();
                symbol_at(
                    p,
                    at + vec2(23., 0.),
                    page.icon(),
                    if active || hover || !enabled {
                        color
                    } else {
                        MUTED
                    },
                    15.,
                );
                let size = if layout.row < 23. { 12.5 } else { 13. };
                let font = if active {
                    forms::strong(ui, size)
                } else {
                    FontId::proportional(size)
                };
                fit_font(
                    p,
                    Rect::from_min_max(rect.min + vec2(40., 0.), rect.max - vec2(25., 0.)),
                    page.name(),
                    font,
                    color,
                );
                if active {
                    p.rect_filled(
                        Rect::from_center_size(rect.right_center() - vec2(15., 0.), vec2(10., 5.)),
                        0.,
                        GREEN,
                    );
                }
                response
                    .widget_info(|| WidgetInfo::selected(Role::Tab, enabled, active, page.name()));
                if enabled {
                    let response = response.on_hover_cursor(CursorIcon::PointingHand);
                    manager.watch(page.target(), &response);
                    if response.clicked() {
                        if menu {
                            ui.close();
                        }
                        next = Some(page);
                    }
                } else {
                    response.on_hover_text(page.unavailable(deck, owned));
                }
            }
        }
        ui.allocate_space(vec2(width, y - start.y));
    };
    if menu {
        let h = 44.;
        let strip = Rect::from_min_size(bounds.min, vec2(bounds.width(), h));
        let p = ui.painter();
        p.rect_filled(strip, 0., INK);
        p.hline(strip.x_range(), strip.bottom(), (1., EDGE));
        p.text(
            strip.left_center() + vec2(12., 0.),
            Align2::LEFT_CENTER,
            "SETTINGS",
            FontId::monospace(11.),
            SECONDARY,
        );
        let mut bar = sub(
            ui,
            Rect::from_min_max(strip.min + vec2(82., 6.), strip.max - vec2(12., 4.)),
            "settings index",
        );
        let button = ComboBox::from_id_salt("settings section")
            .width(bar.available_width().min(230.))
            .selected_text(current.name())
            .show_ui(&mut bar, list)
            .response;
        manager.watch("Settings section", &button);
        return (Rect::from_min_max(strip.left_bottom(), bounds.max), next);
    }
    let x = bounds.left() + if bounds.width() < 760. { 192. } else { 212. };
    let rail = Rect::from_min_max(bounds.min, pos2(x, bounds.bottom()));
    let p = ui.painter();
    p.rect_filled(rail, 0., INK);
    p.text(
        bounds.min + vec2(16., layout.title * 0.53),
        Align2::LEFT_CENTER,
        "Settings",
        forms::strong(ui, 18.),
        PAPER,
    );
    p.hline(rail.x_range(), bounds.top() + layout.title - 1., (1., EDGE));
    p.vline(x, bounds.y_range(), (1., EDGE));
    let mut nav = sub(
        ui,
        Rect::from_min_max(bounds.min + vec2(0., layout.title), rail.max),
        "settings sections",
    );
    ScrollArea::vertical()
        .id_salt("settings groups")
        .show(&mut nav, list);
    (
        Rect::from_min_max(pos2(x + 1., bounds.top()), bounds.max),
        next,
    )
}

impl Page {
    fn icon(self) -> Icon {
        match self {
            Self::General => Icon::Gear,
            Self::Guide => Icon::Book,
            Self::External => Icon::Folder,
            Self::Usage => Icon::Gauge,
            Self::Diagnostics => Icon::Pulse,
            Self::Accounts => Icon::Cloud,
            Self::Local => Icon::Model,
            Self::Server => Icon::Display,
            Self::Recipes => Icon::Bulb,
            Self::Routing => Icon::Sliders,
            Self::Voice => Icon::Voice,
            #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
            Self::Browser => Icon::Globe,
            Self::Mcp => Icon::Plug,
            Self::Plugins => Icon::Layout,
            Self::WebSearch => Icon::Search,
            Self::ServiceKeys => Icon::Key,
            Self::Peers => Icon::People,
            Self::Messaging => Icon::Chat,
            Self::Control => Icon::Windows,
            Self::About => Icon::Info,
        }
    }
}

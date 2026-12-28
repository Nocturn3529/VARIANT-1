use super::*;

impl Page {
    pub(in crate::ui) fn aliases(self) -> &'static str {
        match self {
            Self::General => {
                "startup login launch tray menu bar appearance motion reduced density comfortable compact theme new chat canvas meadow fireflies cells mascot logo"
            }
            Self::About => {
                "about variant-1 version release updates folders profile configuration logs health check"
            }
            Self::Guide => "setup onboarding",
            Self::External => "session context saved views child agent evidence capture export",
            Self::Usage => "spending tokens costs performance CPU memory requests",
            Self::Diagnostics => "health connection diagnostics",
            Self::Accounts => {
                "provider center providers api keys provider keys custom endpoints model keys credential access connected services"
            }
            Self::Local => "model library downloads gguf engine prewarm startup",
            Self::Server => "local server host",
            Self::Recipes => "skills",
            Self::Routing => "provider routing fallback",
            Self::Voice => "speech dictation microphone tts playback speed read replies aloud",
            #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
            Self::Browser => "webview tabs managed recording trace",
            Self::Mcp => "connectors model context protocol",
            Self::Plugins => "extensions install",
            Self::WebSearch => {
                "agent tools search provider searxng base url autostart DuckDuckGo Brave Exa Firecrawl Tavily"
            }
            Self::ServiceKeys => "tools and keys tools keys service credentials",
            Self::Peers => "contacts inbox peer messages",
            Self::Messaging => "gateway pairing telegram discord",
            Self::Control => {
                "desktop permissions computer access accessibility screen recording driver"
            }
        }
    }

    fn matches(self, group: &str, term: &str) -> bool {
        let names = format!("{group} {} {}", self.name(), self.aliases()).to_ascii_lowercase();
        term.split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
            .all(|token| names.contains(&token.to_ascii_lowercase()))
    }

    pub(super) fn unavailable(self, deck: &Deck, owned: bool) -> &'static str {
        if deck.epoch == 0 {
            "Reconnect to the host to open this page."
        } else if !owned {
            "Open this page in the main window with a docked chat."
        } else if deck.switching.is_some() || !deck.ready() {
            "Wait for the current chat to finish loading."
        } else {
            "This host or profile does not offer this page."
        }
    }
}

pub(in crate::ui::settings) fn results(
    ui: &mut Ui,
    query: &str,
    deck: &Deck,
    owned: bool,
    open_first: bool,
) -> Option<Page> {
    let mut next = None;
    let mut first = None;
    let has_query = !query.trim().is_empty();
    let mut results = Vec::new();
    for &(group, pages) in GROUPS {
        for &page in pages {
            if page.matches(group, query) {
                results.push((group, page));
            }
        }
    }
    if results.is_empty() {
        ui.add_space(8.);
        ui.label("No matching settings.");
        ui.weak("Try a page name, such as Accounts, or a setting, such as motion.");
        return None;
    }
    ScrollArea::vertical()
        .id_salt(("find settings results", &results))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let mut previous = "";
            for (group, page) in results {
                if group != previous {
                    forms::section(ui, group);
                    previous = group;
                }
                let enabled = page.available(deck, owned);
                let detail = if enabled {
                    page.summary()
                } else {
                    page.unavailable(deck, owned)
                };
                let width = ui.available_width();
                let hint = ui.painter().layout(
                    detail.into(),
                    FontId::proportional(12.),
                    MUTED,
                    (width - 62.).max(1.),
                );
                let height = 34. + hint.size().y;
                let (rect, hit) = ui.allocate_exact_size(
                    vec2(width, height),
                    if enabled {
                        Sense::click()
                    } else {
                        Sense::hover()
                    },
                );
                hit.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, page.name()));
                let lead = enabled && first.is_none() && has_query;
                if lead {
                    first = Some(page);
                }
                let p = ui.painter();
                let highlight = enabled && (hit.has_focus() || hit.hovered());
                if highlight || lead {
                    p.rect_filled(
                        rect,
                        0.,
                        if highlight {
                            RAISED
                        } else {
                            Color32::from_gray(28)
                        },
                    );
                }
                let color = if enabled { PAPER } else { MUTED };
                symbol_at(
                    p,
                    rect.left_center() + vec2(16., 0.),
                    page.icon(),
                    color,
                    15.,
                );
                p.text(
                    rect.min + vec2(34., 6.),
                    Align2::LEFT_TOP,
                    page.name(),
                    forms::strong(ui, 13.),
                    color,
                );
                p.galley(rect.min + vec2(34., 26.), hint, MUTED);
                if lead {
                    p.rect_filled(
                        Rect::from_center_size(rect.right_center() - vec2(14., 0.), vec2(10., 5.)),
                        0.,
                        GREEN,
                    );
                }
                if enabled && hit.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                    next = Some(page);
                }
            }
        });
    if next.is_none() && open_first {
        next = first;
    }
    next
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_search_never_enables_a_restricted_page() {
        for (term, page) in [
            ("provider-keys", Page::Accounts),
            ("Custom Endpoints", Page::Accounts),
            ("provider-routing", Page::Routing),
            ("tools-keys", Page::ServiceKeys),
            ("session-context", Page::External),
            ("health", Page::Diagnostics),
            ("About", Page::About),
            ("About VARIANT-1", Page::About),
            ("API keys", Page::Accounts),
        ] {
            assert!(page.matches("", term));
        }
        let deck = Deck::default();
        assert!(!Page::Plugins.available(&deck, true));
        assert!(Page::Usage.unavailable(&deck, true).contains("Reconnect"));
        assert!(Page::General.available(&deck, false));
        let mut deck = Deck::default();
        deck.online(1);
        deck.active = "a".into();
        deck.chats.entry(deck.active.clone()).or_default().loaded = true;
        deck.plugin_review = true;
        assert!(Page::Plugins.available(&deck, true));
        assert!(!Page::Plugins.available(&deck, false));
        assert!(
            Page::Plugins
                .unavailable(&deck, false)
                .contains("main window")
        );
    }
}

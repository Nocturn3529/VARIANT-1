use super::*;
use crate::ui::local_models::rows as model_rows;
mod example;

pub(super) enum Action {
    Page(Page),
    Choose,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Selection {
    Unknown,
    Missing,
    Unavailable,
    Selected,
}

fn selection(deck: &Deck) -> Selection {
    let Some(chat) = deck
        .current()
        .filter(|c| c.loaded && deck.epoch > 0 && deck.switching.is_none())
    else {
        return Selection::Unknown;
    };
    if chat.route["model"]
        .as_str()
        .is_none_or(|s| s.trim().is_empty())
    {
        return Selection::Missing;
    }
    if !deck.catalog_loaded {
        return Selection::Unknown;
    }
    if deck
        .catalog
        .iter()
        .any(|item| item.key.matches(&chat.route) && item.disabled_reason.is_none())
    {
        Selection::Selected
    } else {
        Selection::Unavailable
    }
}

fn needs_setup(deck: &Deck) -> bool {
    deck.ready()
        && deck
            .current()
            .is_some_and(|c| c.lines.is_empty() && c.pending.is_none())
        && matches!(selection(deck), Selection::Missing | Selection::Unavailable)
}

fn setup_row(
    ui: &mut Ui,
    manager: &mut sidebar::Manager,
    label: &'static str,
    detail: &str,
    enabled: bool,
) -> bool {
    let icon = match label {
        "Open Accounts" => Icon::Cloud,
        "Browse local models" => Icon::Display,
        "Review existing server" => Icon::Plug,
        _ => Icon::Model,
    };
    let width = ui.available_width();
    let text_width = (width - 76.).max(50.);
    let hint = ui.painter().layout(
        detail.into(),
        FontId::proportional(12.),
        Color32::from_gray(162),
        text_width,
    );
    let (rect, hit) = ui.allocate_exact_size(
        vec2(width, (hint.size().y + 44.).max(64.)),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    manager.watch(label, &hit);
    let p = ui.painter();
    let hover = enabled && (hit.has_focus() || hit.hovered());
    if hover {
        p.rect_filled(rect, 0., RAISED);
        p.rect_filled(
            Rect::from_min_size(rect.left_center() - vec2(0., 10.), vec2(2., 20.)),
            0.,
            GREEN,
        );
    }
    p.hline(rect.x_range(), rect.bottom(), (1., SOFT_LINE));
    let tint = if enabled { PAPER } else { MUTED };
    let x = rect.left() + 44.;
    let y = rect.center().y - (hint.size().y + 20.) * 0.5;
    symbol_at(
        p,
        rect.left_center() + vec2(20., 0.),
        icon,
        if hover {
            GREEN
        } else if enabled {
            SECONDARY
        } else {
            MUTED
        },
        17.,
    );
    p.text(
        pos2(x, y),
        Align2::LEFT_TOP,
        label,
        forms::strong(ui, 13.5),
        tint,
    );
    p.galley(pos2(x, y + 21.), hint, MUTED);
    symbol(
        p,
        rect.right_center() - vec2(18., 0.),
        Icon::ChevronRight,
        MUTED,
    );
    hit.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, label));
    if enabled {
        hit.on_hover_cursor(CursorIcon::PointingHand).clicked()
    } else {
        false
    }
}

fn guidance(ui: &mut Ui, deck: &Deck, detached: bool) {
    if detached {
        ui.label("Dock this chat to change its model or connect a server.");
        return;
    }
    match selection(deck) {
        Selection::Unknown => {
            ui.label("Model status is unavailable for this chat.");
        }
        Selection::Missing => {
            ui.label(
                if deck.catalog_loaded && !deck.catalog.iter().any(|c| c.disabled_reason.is_none())
                {
                    "No models are available yet. Set up an account, a local model or a server."
                } else {
                    "Choose a model for this chat."
                },
            );
        }
        Selection::Unavailable => {
            let local = deck.current().is_some_and(|chat| {
                chat.route["mode"] == "local" || chat.route["provider"] == "local"
            });
            ui.label(if local {
                "This chat’s local model is unavailable. Check the engine or review the existing server."
            } else {
                "This chat’s model is unavailable. Check the provider account or choose another model."
            });
        }
        Selection::Selected => {
            if let Some(chat) = deck.current() {
                ui.weak("Selected for this chat");
                ui.strong(chat.model_label());
                ui.add(Label::new(example::destination(deck)).wrap());
            }
        }
    }
}

fn guide(
    ui: &mut Ui,
    deck: &Deck,
    detached: bool,
    manager: &mut sidebar::Manager,
) -> Option<Action> {
    if detached || needs_setup(deck) || !matches!(selection(deck), Selection::Missing) {
        model_rows::inset(ui, |ui| guidance(ui, deck, detached));
    }
    ui.add_space(8.);
    forms::section(ui, "Model sources");
    let previous_spacing = ui.spacing().item_spacing.y;
    ui.spacing_mut().item_spacing.y = 0.;
    let accounts = setup_row(
        ui,
        manager,
        "Open Accounts",
        "Review credential access before signing in or adding an API key.",
        Page::Accounts.enabled(deck),
    );
    let local = setup_row(
        ui,
        manager,
        "Browse local models",
        "Find a model to download or load a GGUF file from this computer.",
        !detached && Page::Local.enabled(deck),
    );
    let server = setup_row(
        ui,
        manager,
        "Review existing server",
        "Review the address and model before connecting this chat.",
        !detached && Page::Server.enabled(deck),
    );
    let can_pick = !detached
        && deck.ready()
        && deck
            .current()
            .is_some_and(|c| c.pending.is_none() && c.controls_idle());
    ui.spacing_mut().item_spacing.y = previous_spacing;
    ui.add_space(8.);
    forms::section(ui, "Current chat");
    let choose = setup_row(
        ui,
        manager,
        "Open model picker",
        "Choose a model for this chat. Other chats keep their settings.",
        can_pick,
    );
    if accounts {
        Some(Action::Page(Page::Accounts))
    } else if local {
        Some(Action::Page(Page::Local))
    } else if server {
        Some(Action::Page(Page::Server))
    } else if choose {
        Some(Action::Choose)
    } else {
        None
    }
}

impl Desktop {
    pub(in crate::ui) fn model_setup_needed(&self) -> bool {
        matches!(
            selection(&self.deck),
            Selection::Missing | Selection::Unavailable
        )
    }

    pub(in crate::ui) fn draft_needs_setup(&self) -> bool {
        self.model_setup_needed()
            && self.deck.current().is_some_and(|chat| {
                crate::goals::shortcut(&chat.draft).is_none()
                    && !chat.draft.split_whitespace().next().is_some_and(|command| {
                        // Both commands have local host replies. /remember
                        // only explains its retirement, so omit it in menus.
                        command.eq_ignore_ascii_case("/system-status")
                            || command.eq_ignore_ascii_case("/remember")
                    })
            })
    }

    pub(in crate::ui) fn route_to_setup(&mut self, ctx: &Context) {
        if self.pinned || self.windows.contains(&self.deck.active) {
            if let Some(chat) = self.deck.chats.get_mut(&self.deck.active) {
                chat.notice = "Dock the chat to set up a model. Your draft is still here.".into();
            }
        } else {
            self.open_model_onboarding(ctx);
        }
    }

    pub(in crate::ui) fn can_open_local_setup(&self) -> bool {
        !self.pinned && !self.windows.contains(&self.deck.active) && Page::Local.enabled(&self.deck)
    }

    pub(in crate::ui) fn open_local_setup(&mut self, ctx: &Context) {
        if self.can_open_local_setup() {
            let request = self.settings_page(Page::Local);
            self.post(request);
            ctx.request_repaint();
        }
    }

    pub(in crate::ui) fn open_setup(&mut self, ctx: &Context) {
        if !self.pinned && !self.windows.contains(&self.deck.active) {
            self.menu = false;
            self.leave_settings();
            self.settings = Settings {
                open: true,
                guide: true,
                ..Default::default()
            };
            ctx.request_repaint();
        }
    }

    pub(super) fn setup_page(&mut self, ui: &mut Ui) -> Option<Action> {
        let action = guide(
            ui,
            &self.deck,
            self.pinned || self.windows.contains(&self.deck.active),
            &mut self.manager,
        );
        if action.is_none() {
            self.example_guide(ui);
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn current() -> Deck {
        let mut deck = Deck::default();
        deck.online(1);
        deck.active = "orchard".into();
        deck.ingest(json!({"type":"chat:session","session":{
            "id":"orchard","messages":[], "model_route":{}}}));
        assert!(deck.ready());
        deck
    }

    pub(super) fn options(deck: &mut Deck, enabled: bool) -> Value {
        let req = deck.refresh_models();
        json!({"type":"model:options","request_id":req["request_id"],"session_id":"orchard",
            "current":{"provider":"garden","model":"apple","mode":"cloud"},
            "providers":[{"id":"garden","mode":"cloud","configured":enabled,"models":[{"id":"apple"}]}]})
    }

    #[test]
    fn setup_uses_only_the_selected_chat_and_latest_model_list() {
        let mut deck = current();
        assert!(needs_setup(&deck));
        let old = options(&mut deck, true);
        let disabled = options(&mut deck, false);
        deck.ingest(old);
        assert!(!deck.catalog_loaded);
        deck.ingest(disabled);
        assert_eq!(selection(&deck), Selection::Unavailable);
        assert!(needs_setup(&deck));
        let active = options(&mut deck, true);
        assert_eq!(selection(&deck), Selection::Unknown);
        let mut foreign = active.clone();
        foreign["session_id"] = json!("other");
        deck.ingest(foreign);
        assert!(!deck.catalog_loaded);
        deck.ingest(active);
        assert_eq!(selection(&deck), Selection::Selected);
        assert!(!needs_setup(&deck));
        deck.chats.get_mut("orchard").unwrap().route["provider"] = json!("another");
        assert!(needs_setup(&deck));
        deck.offline();
        assert!(!deck.catalog_loaded && !needs_setup(&deck));
    }

    #[test]
    fn loading_busy_and_populated_chats_skip_first_run_guidance() {
        let mut deck = current();
        deck.switching = Some(("next".into(), Instant::now()));
        assert!(!needs_setup(&deck));
        deck.switching = None;
        deck.chats.get_mut("orchard").unwrap().draft = "A private draft".into();
        assert!(needs_setup(&deck));
        deck.submit().unwrap();
        assert!(!needs_setup(&deck));
        let mut deck = current();
        deck.ingest(json!({"type":"chat:session","session":{"id":"orchard",
            "messages":[{"role":"user","content":"A saved question"}]}}));
        assert!(!needs_setup(&deck));
    }

    #[test]
    fn setup_distinguishes_local_and_account_failures_without_changing_the_chat() {
        let mut deck = current();
        let mut data = options(&mut deck, false);
        data["current"] = json!({});
        deck.ingest(data);
        let ctx = Context::default();
        let status = |deck: &Deck| {
            super::super::tests::render(&ctx, None, 302., |ui| {
                guidance(ui, deck, false);
                None
            })
            .0
        };
        assert!(
            status(&deck)
                .keys()
                .any(|label| label.starts_with("No models are available"))
        );
        for (provider, mode, expected, unexpected) in [
            ("garden", "cloud", "provider account", "engine"),
            ("local", "local", "engine", "provider account"),
        ] {
            let chat = deck.chats.get_mut("orchard").unwrap();
            chat.draft = "Unsent".into();
            let route = json!({"mode":mode,"provider":provider,"model":"apple"});
            chat.route = route.clone();
            let labels = status(&deck);
            assert!(labels.keys().any(|label| label.contains(expected)));
            assert!(!labels.keys().any(|label| label.contains(unexpected)));
            assert_eq!(deck.current().unwrap().route, route);
            assert_eq!(deck.current().unwrap().draft, "Unsent");
            assert!(deck.setting.is_none());
        }
    }

    #[test]
    fn guide_only_navigates_when_clicked_and_never_selects_a_model() {
        let deck = current();
        for width in [270., 280., 330., 420., 580., 720.] {
            let ctx = Context::default();
            let draw = |hit, detached| {
                let mut action = None;
                let (labels, _) = super::super::tests::render(&ctx, hit, width, |ui| {
                    action = guide(ui, &deck, detached, &mut sidebar::Manager::default());
                    None
                });
                (labels, action)
            };
            let (labels, idle) = draw(None, false);
            assert!(idle.is_none());
            assert!(matches!(
                draw(Some(labels["Open Accounts"]), false).1,
                Some(Action::Page(Page::Accounts))
            ));
            assert!(matches!(
                draw(Some(labels["Browse local models"]), false).1,
                Some(Action::Page(Page::Local))
            ));
            assert!(matches!(
                draw(Some(labels["Review existing server"]), false).1,
                Some(Action::Page(Page::Server))
            ));
            assert!(matches!(
                draw(Some(labels["Open model picker"]), false).1,
                Some(Action::Choose)
            ));
            let (labels, idle) = draw(None, true);
            assert!(idle.is_none());
            assert!(draw(Some(labels["Open model picker"]), true).1.is_none());
            assert!(draw(Some(labels["Browse local models"]), true).1.is_none());
            assert!(
                draw(Some(labels["Review existing server"]), true)
                    .1
                    .is_none()
            );
            assert!(deck.setting.is_none());
        }
    }
}

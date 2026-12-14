use super::*;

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
    ui.add_space(6.);
    ui.separator();
    ui.add_space(6.);
    let mut row = |ui: &mut Ui| {
        let hit = ui.add_enabled(
            enabled,
            Button::new(label)
                .corner_radius(3.)
                .min_size(vec2(168., 26.)),
        );
        manager.watch(label, &hit);
        ui.add(Label::new(detail).wrap());
        hit.clicked()
    };
    if ui.available_width() >= 420. {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 14.;
            row(ui)
        })
        .inner
    } else {
        ui.vertical(row).inner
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
    ui.heading("Get started");
    ui.add_space(6.);
    guidance(ui, deck, detached);
    let accounts = setup_row(
        ui,
        manager,
        "Open Accounts",
        "Review Credential access → Model providers before signing in or saving a key. Restart if access changes. Other apps’ sign-ins stay separate.",
        Page::Accounts.enabled(deck),
    );
    let local = setup_row(
        ui,
        manager,
        "Browse local models",
        "Check llama.cpp in Engine. Use Find models when available, or add a GGUF file to models/user and refresh.",
        !detached && Page::Local.enabled(deck),
    );
    let server = setup_row(
        ui,
        manager,
        "Review existing server",
        "View the saved address and model without contacting the server. Confirm separately to connect this chat.",
        !detached && Page::Server.enabled(deck),
    );
    let can_pick = !detached
        && deck.ready()
        && deck
            .current()
            .is_some_and(|c| c.pending.is_none() && c.controls_idle());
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
    pub(in crate::ui) fn open_setup(&mut self, ctx: &Context) {
        if !self.pinned && self.config.runtime == Runtime::Native {
            self.menu = false;
            self.settings = Settings {
                open: true,
                guide: true,
                ..Default::default()
            };
            ctx.request_repaint();
        }
    }

    pub(in crate::ui) fn setup_hint(&mut self, ui: &mut Ui, area: Rect) {
        if self.pinned
            || self.config.runtime != Runtime::Native
            || self.menu
            || area.width() < 216.
            || area.height() < 216.
            || !needs_setup(&self.deck)
        {
            return;
        }
        let center = area.center() + vec2(0., 62.);
        let rect = Rect::from_center_size(center, vec2(149., 31.));
        let hit = ui.put(
            rect,
            Button::new(RichText::new("Set up a model").color(PAPER))
                .corner_radius(15.)
                .fill(Color32::from_gray(30))
                .stroke((1., Color32::from_gray(60))),
        );
        self.manager.watch("Set up a model", &hit);
        if hit.on_hover_cursor(CursorIcon::PointingHand).clicked() {
            self.open_setup(ui.ctx());
        }
    }

    pub(super) fn setup_page(&mut self, ui: &mut Ui) -> Option<Action> {
        guide(
            ui,
            &self.deck,
            self.pinned || self.windows.contains(&self.deck.active),
            &mut self.manager,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn current() -> Deck {
        let mut deck = Deck::default();
        deck.online(1);
        deck.active = "orchard".into();
        deck.ingest(json!({"type":"chat:session","session":{
            "id":"orchard","messages":[], "model_route":{}}}));
        assert!(deck.ready());
        deck
    }

    fn options(deck: &mut Deck, enabled: bool) -> Value {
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
    fn loading_busy_and_populated_chats_hide_the_setup_hint() {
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
        for width in [280., 330., 420., 580.] {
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

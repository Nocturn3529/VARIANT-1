use super::*;
use crate::ui::settings::Page as Destination;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Step {
    Welcome,
    Local,
    Cloud,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Action {
    Back,
    Later,
    Models,
    Local,
    Cloud,
    Library,
    Server,
    Accounts,
    GoModels,
}

pub(super) fn placement(screen: Rect, composer: Rect, model: Rect) -> (Pos2, f32, f32) {
    let bounds = screen.shrink(8.);
    let width = composer
        .width()
        .clamp(302., 656.)
        .min(bounds.width().max(90.));
    let x = model
        .left()
        .min((composer.right() - width).max(composer.left()))
        .min(bounds.right() - width)
        .max(bounds.left());
    let bottom = (model.top() - 7.).min(bounds.bottom());
    let height = (bottom - bounds.top() - 60.).clamp(134., 460.);
    (pos2(x, bottom), width, height)
}

fn row(
    ui: &mut Ui,
    manager: &mut sidebar::Manager,
    title: &'static str,
    detail: &str,
    icon: Icon,
    enabled: bool,
) -> bool {
    let (rect, hit) = ui.allocate_exact_size(
        vec2(ui.available_width(), 70.),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    hit.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, title));
    let p = ui.painter();
    let hot = enabled && (hit.hovered() || hit.has_focus());
    p.rect(
        rect,
        8.,
        if hot { RAISED } else { Color32::from_gray(24) },
        (1., if hot { MUTED } else { Color32::from_gray(54) }),
        StrokeKind::Inside,
    );
    let tint = if enabled { PAPER } else { MUTED };
    let tile = Rect::from_center_size(rect.left_center() + vec2(33., 0.), Vec2::splat(36.));
    p.rect(
        tile,
        8.,
        RAISED,
        (1., Color32::from_gray(54)),
        StrokeKind::Inside,
    );
    symbol_at(
        p,
        tile.center(),
        icon,
        if hot { PAPER } else { SECONDARY },
        20.,
    );
    let left = rect.left() + 65.;
    let right = rect.right() - 37.;
    let center = rect.center().y;
    fit_font(
        p,
        Rect::from_min_max(pos2(left, center - 19.), pos2(right, center)),
        title,
        forms::strong(ui, 14.),
        tint,
    );
    fit(
        p,
        Rect::from_min_max(pos2(left, center + 1.), pos2(right, center + 19.)),
        detail,
        12.,
        if hot {
            SECONDARY
        } else {
            Color32::from_gray(163)
        },
    );
    let tip = rect.right_center() - vec2(22., 0.);
    for dy in [-4., 4.] {
        p.line_segment([tip + vec2(-2., dy), tip + vec2(2., 0.)], (1.35, MUTED));
    }
    if enabled {
        manager.watch(title, &hit);
        hit.on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text(detail)
            .clicked()
    } else {
        hit.on_hover_text("Wait for the model service to connect.");
        false
    }
}

fn panel(ui: &mut Ui, step: Step, deck: &Deck, manager: &mut sidebar::Manager) -> Option<Action> {
    let mut next = None;
    let local = if cfg!(target_os = "macos") {
        "On this Mac"
    } else {
        "On this computer"
    };
    let available = deck.catalog_loaded && deck.catalog.iter().any(|c| c.disabled_reason.is_none());
    let (heading, subtitle) = match step {
        Step::Welcome => (
            "Welcome to VARIANT-1",
            "Where would you like to run your first model?",
        ),
        Step::Local => (
            "Choose a local model",
            "Use an installed GGUF file or find one to download.",
        ),
        Step::Cloud => (
            "Connect a provider",
            "Your provider will process the messages you send.",
        ),
    };
    let welcome = step == Step::Welcome;
    ui.spacing_mut().item_spacing.y = 0.;
    let width = ui.available_width();
    let height = if welcome {
        (width * 54. / 236.).min(109.)
    } else {
        39.
    };
    let (_, banner) = ui.allocate_space(vec2(width, height));
    if welcome {
        setup_art(ui, banner, !settings::reduced_motion(ui.ctx()));
    }
    let close = Rect::from_center_size(banner.right_top() + vec2(-25., 25.), Vec2::splat(25.));
    if tool(ui, "Close setup", close, Icon::Close, false).clicked() {
        next = Some(Action::Later);
    }
    Frame::new()
        .inner_margin(Margin {
            left: 25,
            right: 25,
            top: 0,
            bottom: 20,
        })
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 9.;
            ui.set_width((width - 50.).max(160.));
            if welcome {
                let (_, rect) = ui.allocate_space(vec2(ui.available_width(), 28.));
                let font = forms::strong(ui, 22.);
                let p = ui.painter();
                let text = p.text(
                    rect.left_center(),
                    Align2::LEFT_CENTER,
                    "Welcome to VARIANT",
                    font.clone(),
                    PAPER,
                );
                let dash = p.text(
                    text.right_center(),
                    Align2::LEFT_CENTER,
                    "-",
                    font.clone(),
                    GREEN,
                );
                p.text(dash.right_center(), Align2::LEFT_CENTER, "1", font, PAPER);
            } else {
                ui.label(
                    RichText::new(heading)
                        .font(forms::strong(ui, 21.))
                        .color(PAPER),
                );
            }
            ui.add(Label::new(RichText::new(subtitle).size(13.).color(SECONDARY)).wrap());
            ui.add_space(11.);
            if needs_go_list(deck)
                && row(
                    ui,
                    manager,
                    "List Go models…",
                    "Review the request in Accounts.",
                    Icon::Refresh,
                    deck.ready(),
                )
            {
                next = Some(Action::GoModels);
            }
            match step {
                Step::Welcome => {
                    if row(
                        ui,
                        manager,
                        local,
                        "Download a model and work offline.",
                        Icon::Display,
                        Destination::Local.enabled(deck),
                    ) {
                        next = Some(Action::Local);
                    }
                    if row(
                        ui,
                        manager,
                        "With a cloud provider",
                        "Sign in with an account or use an API key.",
                        Icon::Cloud,
                        Destination::Accounts.enabled(deck),
                    ) {
                        next = Some(Action::Cloud);
                    }
                }
                Step::Local => {
                    if row(
                        ui,
                        manager,
                        "Browse local models",
                        "Choose a GGUF or review engine setup.",
                        Icon::Folder,
                        Destination::Local.enabled(deck),
                    ) {
                        next = Some(Action::Library);
                    }
                    if row(
                        ui,
                        manager,
                        "Review existing server",
                        "Check the address before connecting.",
                        Icon::Pulse,
                        Destination::Server.enabled(deck),
                    ) {
                        next = Some(Action::Server);
                    }
                }
                Step::Cloud => {
                    if row(
                        ui,
                        manager,
                        "Open Accounts",
                        "Sign in, add a key or set up an endpoint.",
                        Icon::Gear,
                        Destination::Accounts.enabled(deck),
                    ) {
                        next = Some(Action::Accounts);
                    }
                    let guide = "Enable Model providers under Credential access before signing in. \
                         Restart if access changes.";
                    ui.add(Label::new(RichText::new(guide).size(12.).color(SECONDARY)).wrap());
                }
            }
            if available
                && row(
                    ui,
                    manager,
                    "Choose an available model",
                    "Use a configured model for this chat.",
                    Icon::Model,
                    deck.ready(),
                )
            {
                next = Some(Action::Models);
            }
            ui.add_space(10.);
            ui.horizontal_wrapped(|ui| {
                if step != Step::Welcome && ui.button("Back").clicked() {
                    next = Some(Action::Back);
                }
                let later = ui
                    .add(
                        Label::new(RichText::new("Set up later").size(13.).color(SECONDARY))
                            .sense(Sense::click()),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand);
                manager.watch("Set up later", &later);
                if later.clicked() {
                    next = Some(Action::Later);
                }
                if welcome && ui.available_width() > 182. {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new("You can switch models anytime.")
                                .size(11.)
                                .color(Color32::from_gray(165)),
                        );
                    });
                } else if !welcome
                    && !available
                    && ui.add(Button::new("Model picker").frame(false)).clicked()
                {
                    next = Some(Action::Models);
                }
            });
        });
    next
}

impl Desktop {
    pub(in crate::ui) fn open_model_onboarding(&mut self, ctx: &Context) {
        if self.pinned
            || self.windows.contains(&self.deck.active)
            || !self.deck.ready()
            || self.deck.setting.is_some()
            || self.settings.open
            || !self
                .deck
                .current()
                .is_some_and(|chat| chat.pending.is_none() && chat.controls_idle())
        {
            self.menu = false;
            return;
        }
        self.models.open();
        self.models.onboarding = Some(match self.models.walkthrough {
            Walkthrough::Cloud => Step::Cloud,
            Walkthrough::Local => Step::Local,
            _ => Step::Welcome,
        });
        self.menu = true;
        ctx.request_repaint();
    }

    fn setup_progress(&mut self, path: Walkthrough) {
        if self.trial_profile {
            self.models.walkthrough = path;
        } else if self
            .models
            .walkthrough
            .store(&self.config.data, path)
            .is_err()
        {
            self.deck.notice = "Could not save setup progress for the next launch.".into();
        }
    }

    pub(super) fn onboarding_panel(&mut self, ui: &mut Ui, step: Step, height: f32) {
        if !self.deck.ready()
            || self.deck.setting.is_some()
            || self.settings.open
            || !self
                .deck
                .current()
                .is_some_and(|c| c.pending.is_none() && c.controls_idle())
        {
            self.menu = false;
            return;
        }
        let choice = ScrollArea::vertical()
            .id_salt(("guided model setup", step))
            .max_height(height)
            .auto_shrink([false, true])
            .show(ui, |ui| panel(ui, step, &self.deck, &mut self.manager))
            .inner;
        let Some(action) = choice else { return };
        match action {
            Action::Later => {
                self.setup_progress(Walkthrough::Later);
                self.menu = false;
            }
            Action::Back => {
                self.setup_progress(Walkthrough::Start);
                self.models.onboarding = Some(Step::Welcome);
            }
            Action::Local => self.models.onboarding = Some(Step::Local),
            Action::Cloud => self.models.onboarding = Some(Step::Cloud),
            Action::Models => self.models.open(),
            Action::GoModels => self.open_go_listing(ui.ctx()),
            Action::Accounts | Action::Server | Action::Library => {
                let page = match action {
                    Action::Accounts => Destination::Accounts,
                    Action::Library => Destination::Local,
                    _ => Destination::Server,
                };
                if page.enabled(&self.deck) {
                    self.setup_progress(if step == Step::Cloud {
                        Walkthrough::Cloud
                    } else {
                        Walkthrough::Local
                    });
                    let cmd = self.settings_page(page);
                    self.post(cmd);
                }
            }
        }
        ui.ctx().request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_popup_stays_above_the_trigger_inside_the_content_bounds() {
        for (width, left, composer_width) in [
            (480., 12., 456.),
            (1200., 760., 421.),
            (1200., 300., 774.),
            (480., 280., 180.),
        ] {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, 480.));
            let composer = Rect::from_min_size(pos2(left, 321.), vec2(composer_width, 115.));
            let model = Rect::from_min_size(pos2(left + 44., 393.), vec2(119., 31.));
            {
                let (at, w, h) = placement(screen, composer, model);
                assert!(at.x >= 8. && at.x + w <= screen.right() - 8.);
                assert!(at.x <= model.left() && at.x + w >= model.right());
                assert_eq!(at.y, model.top() - 7.);
                assert!(at.y - h - 24. >= screen.top() + 30.);
            }
        }
    }

    #[test]
    fn setup_steps_only_offer_navigation_and_keep_the_draft_private() {
        let mut deck = Deck::default();
        deck.online(1);
        deck.active = "test".into();
        deck.ingest(serde_json::json!({"type":"chat:session","session":{"id":"test","messages":[], "model_route":{}}}));
        deck.chats.get_mut("test").unwrap().draft = "private draft".into();
        let ctx = Context::default();
        ctx.set_fonts(crate::art::desktop_fonts());
        let mut manager = sidebar::Manager::default();
        for (step, title, action) in [
            (Step::Welcome, "With a cloud provider", Action::Cloud),
            (Step::Cloud, "Open Accounts", Action::Accounts),
            (Step::Local, "Browse local models", Action::Library),
            (Step::Welcome, "List Go models…", Action::GoModels),
            (Step::Cloud, "List Go models…", Action::GoModels),
        ] {
            deck.go_listing_needed = action == Action::GoModels;
            let mut click = None;
            for _ in 0..2 {
                let mut input = RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(368., 390.))),
                    ..Default::default()
                };
                if let Some(pos) = click {
                    input.events.push(Event::PointerMoved(pos));
                    for pressed in [true, false] {
                        input.events.push(Event::PointerButton {
                            pos,
                            button: PointerButton::Primary,
                            pressed,
                            modifiers: Modifiers::NONE,
                        });
                    }
                }
                let mut result = None;
                let mut out = ctx.run_ui(input, |ui| {
                    result = panel(ui, step, &deck, &mut manager);
                });
                out.textures_delta.clear();
                assert_eq!(result, click.map(|_| action));
                for shape in out.shapes {
                    if let Shape::Text(text) = shape.shape {
                        assert!(!text.galley.text().contains("private draft"));
                        if text.galley.text() == title {
                            click = Some(text.visual_bounding_rect().center());
                        }
                    }
                }
                assert!(click.is_some(), "{title}");
            }
        }
        assert_eq!(deck.current().unwrap().draft, "private draft");
        assert!(deck.setting.is_none());
    }
}

use super::*;
use std::cell::Cell;

const INITIAL: State = State {
    login: Login::Off,
    hidden: false,
};

struct Fake {
    state: Cell<State>,
    writes: Cell<usize>,
    accepted: bool,
}

impl Fake {
    fn new() -> Self {
        Self {
            state: Cell::new(INITIAL),
            writes: Cell::new(0),
            accepted: true,
        }
    }
}

impl Control for Fake {
    fn read(&self) -> State {
        self.state.get()
    }
    fn apply(&self, change: Change) -> bool {
        self.writes.set(self.writes.get() + 1);
        if !self.accepted {
            return false;
        }
        let mut data = self.read();
        match change {
            Change::Register => data.login = Login::Approval,
            Change::Unregister => data.login = Login::Off,
            Change::Hide => data.hidden = true,
            Change::Show => data.hidden = false,
        }
        self.state.set(data);
        true
    }
}

#[test]
fn registration_needs_explicit_confirmation_and_approval_is_not_success() {
    let app = Fake::new();
    let mut p = Preferences::default();
    let now = Instant::now();
    p.refresh(&app, now);
    p.confirm(&app, now);
    assert_eq!(app.writes.get(), 0);
    p.pending = Some(Change::Register);
    p.confirm(&app, now);
    p.confirm(&app, now);
    assert_eq!(app.writes.get(), 1);
    assert_eq!(p.notice, Some(APPROVAL));
    assert_eq!(
        app.read(),
        State {
            login: Login::Approval,
            ..INITIAL
        }
    );
    p.refresh(&app, now);
    p.pending = Some(Change::Unregister);
    p.confirm(&app, now);
    assert_eq!(app.read(), INITIAL);
}

#[test]
fn refresh_expiry_unsupported_and_external_changes_retire_review() {
    let app = Fake::new();
    let mut p = Preferences::default();
    let now = Instant::now();
    p.refresh(&app, now);
    p.pending = Some(Change::Register);
    p.refresh(&app, now);
    p.confirm(&app, now);
    p.pending = Some(Change::Register);
    p.confirm(&app, now + Duration::from_secs(120));
    assert_eq!(p.notice, Some(STALE));
    p.refresh(&app, now);
    p.pending = Some(Change::Hide);
    app.state.set(State {
        login: Login::Unavailable,
        ..INITIAL
    });
    p.confirm(&app, now);
    p.refresh(&app, now);
    p.pending = Some(Change::Register);
    p.confirm(&app, now);
    assert_eq!(app.writes.get(), 0);
}

#[test]
fn an_unconfirmed_change_is_never_retried() {
    let app = Fake {
        accepted: false,
        ..Fake::new()
    };
    let mut p = Preferences::default();
    let now = Instant::now();
    p.refresh(&app, now);
    p.pending = Some(Change::Register);
    p.confirm(&app, now);
    assert_eq!(p.notice, Some(CHECK));
    p.confirm(&app, now);
    assert_eq!(app.writes.get(), 1);
    assert_eq!(app.read(), INITIAL);
}

#[test]
fn visibility_only_changes_the_next_start_preference() {
    let app = Fake::new();
    let mut p = Preferences::default();
    let now = Instant::now();
    for (change, hidden) in [(Change::Hide, true), (Change::Show, false)] {
        p.refresh(&app, now);
        p.pending = Some(change);
        p.confirm(&app, now);
        assert_eq!(app.read(), State { hidden, ..INITIAL });
    }
    assert!(!should_hide(false, || panic!(), || panic!()));
    assert!(!should_hide(true, || false, || panic!()));
    assert!(!should_hide(true, || true, || false));
    assert!(should_hide(true, || true, || true));
}

#[test]
fn a_failed_start_restores_the_window_exactly_once() {
    use eframe::egui::{Context, RawInput, ViewportCommand, ViewportId};
    let ctx = Context::default();
    let mut start = Start::Pending;
    let mut out = ctx.run_ui(RawInput::default(), |ui| {
        let ctx = ui.ctx();
        start.first_frame(ctx);
        start.first_frame(ctx);
        start.failed(ctx);
        start.failed(ctx);
    });
    let visibility: Vec<_> = out.viewport_output[&ViewportId::ROOT]
        .commands
        .iter()
        .filter_map(|c| match c {
            ViewportCommand::Visible(show) => Some(*show),
            _ => None,
        })
        .collect();
    out.textures_delta.clear();
    assert_eq!(visibility, [false, true]);
}

#[test]
fn settings_read_and_cancel_do_not_touch_login_items() {
    use eframe::egui::{
        Context, Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, vec2,
    };
    for width in [218.0, 520.0] {
        let ctx = Context::default();
        let fake = Fake::new();
        let mut panel = Preferences::default();
        let now = Instant::now();
        let mut frame = |click: Option<Pos2>, label: &str| {
            let mut input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 700.0))),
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
            let mut output = ctx.run_ui(input, |ui| {
                panel.panel(ui, &fake, now);
                assert!(ui.min_rect().right() <= width + 1.0);
            });
            output.textures_delta.clear();
            output.shapes.iter().find_map(|s| match &s.shape {
                Shape::Text(t) if t.galley.text() == label => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
        };
        for target in [
            "Read startup settings",
            "Open at login…",
            "Cancel",
            "Open at login…",
        ] {
            let pt = frame(None, target).expect(target);
            frame(Some(pt), "");
            assert_eq!(fake.writes.get(), 0);
        }
        let pt = frame(None, "Turn on at login").unwrap();
        frame(Some(pt), "");
        assert_eq!(fake.writes.get(), 1);
        frame(None, "");
        assert_eq!(fake.writes.get(), 1);
    }
}

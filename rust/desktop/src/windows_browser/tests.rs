use super::*;

struct Test {
    ctx: Context,
    controls: Controls,
    state: State,
}

impl Test {
    fn new() -> Self {
        let state = State {
            active: Some(7),
            tabs: vec![
                Tab {
                    id: 7,
                    title: "First".into(),
                    ..Default::default()
                },
                Tab {
                    id: 9,
                    title: "Second".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        Self {
            ctx: Context::default(),
            controls: Controls::default(),
            state,
        }
    }

    fn draw(&mut self, events: Vec<Event>) -> Option<Command> {
        let mut action = None;
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(270., 310.))),
            events,
            ..Default::default()
        };
        let tab = self
            .state
            .tabs
            .iter()
            .find(|t| Some(t.id) == self.state.active)
            .unwrap();
        let mut output = self.ctx.run_ui(input, |ui| {
            self.controls.keyboard(ui.ctx(), "owner", tab.id);
            let (guest, next) =
                self.controls
                    .draw(ui, "owner", &self.state, tab, &mut Targets::default());
            assert!(guest.is_positive() && ui.clip_rect().contains_rect(guest));
            assert!(guest.top() >= 68.);
            if action.is_none() {
                action = next;
            }
        });
        output.textures_delta.clear();
        action
    }

    fn click(&mut self, x: f32, y: f32, button: PointerButton) -> Option<Command> {
        let pos = pos2(x, y);
        let mut events = vec![Event::PointerMoved(pos)];
        for pressed in [true, false] {
            events.push(Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: Modifiers::NONE,
            });
        }
        self.draw(events)
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) -> Option<Command> {
        self.draw(
            [true, false]
                .map(|pressed| Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers,
                })
                .to_vec(),
        )
    }
}

#[test]
fn selecting_and_closing_target_the_tab_under_the_pointer() {
    let mut t = Test::new();
    t.draw(vec![]);
    assert!(matches!(
        t.click(151., 15., PointerButton::Primary),
        Some(Command::Select(9))
    ));
    t.state.active = Some(9);
    t.draw(vec![]);
    assert!(matches!(
        t.click(108., 15., PointerButton::Primary),
        Some(Command::Close(7))
    ));
    assert!(matches!(
        t.click(38., 15., PointerButton::Middle),
        Some(Command::Close(7))
    ));
    assert!(matches!(
        t.click(255., 15., PointerButton::Primary),
        Some(Command::Add)
    ));
}

#[test]
fn address_enter_uses_the_edited_text_after_redirect_and_tab_switch() {
    let mut t = Test::new();
    t.draw(vec![]);
    t.draw(vec![Event::Text("http://127.0.0.1:7190/new".into())]);
    t.state.tabs[0].url = "https://example.invalid/redirect".into();
    t.draw(vec![]);
    t.state.active = Some(9);
    t.draw(vec![]);
    t.state.active = Some(7);
    t.draw(vec![]);
    t.key(Key::L, Modifiers::COMMAND);
    assert!(
        matches!(t.key(Key::Enter,Modifiers::NONE),Some(Command::Navigate(7,url)) if url=="http://127.0.0.1:7190/new")
    );
    t.draw(vec![]);
    t.state.tabs.retain(|tab| tab.id != 7);
    t.state.active = Some(9);
    t.draw(vec![]);
    assert!(!t.controls.addresses.contains_key(&7));
}

#[test]
fn active_download_has_explicit_decisions_and_does_not_follow_another_tab() {
    let mut t = Test::new();
    t.state.downloads.push(Download {
        id: 24,
        tab: 7,
        source: "localhost".into(),
        name: "manual.txt".into(),
        received: 0,
        total: Some(65536),
        phase: Phase::Review,
    });
    t.draw(vec![]);
    assert!(matches!(
        t.click(172., 99., PointerButton::Primary),
        Some(Command::Save(24))
    ));
    assert!(matches!(
        t.click(234., 99., PointerButton::Primary),
        Some(Command::Cancel(24))
    ));
    t.state.downloads[0].phase = Phase::Saving;
    t.draw(vec![]);
    assert!(t.click(172., 99., PointerButton::Primary).is_none());
    t.state.active = Some(9);
    t.draw(vec![]);
    assert!(t.click(234., 99., PointerButton::Primary).is_none());
    t.state.active = Some(7);
    t.state.downloads[0].phase = Phase::Cancelled;
    t.draw(vec![]);
    assert!(matches!(
        t.click(234., 99., PointerButton::Primary),
        Some(Command::Dismiss(24))
    ));
}

#[test]
fn navigation_buttons_respect_history_and_loading() {
    let mut t = Test::new();
    t.draw(vec![]);
    assert!(t.click(18., 49., PointerButton::Primary).is_none());
    assert!(t.click(44., 49., PointerButton::Primary).is_none());
    t.state.tabs[0].can_back = true;
    t.state.tabs[0].can_reload = true;
    t.draw(vec![]);
    assert!(matches!(
        t.click(18., 49., PointerButton::Primary),
        Some(Command::Back(7))
    ));
    assert!(matches!(
        t.click(70., 49., PointerButton::Primary),
        Some(Command::Reload(7))
    ));
    t.state.tabs[0].loading = true;
    t.draw(vec![]);
    assert!(matches!(
        t.click(70., 49., PointerButton::Primary),
        Some(Command::Stop(7))
    ));
}

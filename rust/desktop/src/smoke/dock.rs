use super::*;
use eframe::egui::ViewportCommand;

impl Smoke {
    fn hold_header(&mut self, pos: Pos2, pressed: bool) {
        self.input.push(Event::PointerMoved(pos));
        self.input.push(Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }

    pub(super) fn docking(&mut self, app: &mut Desktop, ctx: &Context) -> bool {
        let root = self.fixture_root().join("Review 東京");
        if self.assign_project(app, root) {
            return true;
        }
        if self.step != 15 {
            return false;
        }
        assert_eq!(app.deck.active, self.first);
        let loaded = app.browser.loaded(&self.first, "first", 1);
        if !app.deck.ready() || app.files.busy() || app.files.changes.busy() {
            return true;
        }
        let slot = |name| app.pane_slot(name).unwrap();
        let verify_browser = || {
            assert!(app.drop_hint().is_none());
            app.browser
                .assert_guest_bounds(&self.first, slot("Browser"), ctx.pixels_per_point());
        };
        let target = |label: &str| app.manager.targets[label];
        let action = match self.answer_step {
            0 if loaded => "Project files",
            1 if app.files.open => "Review changes",
            2 if app.files.changes.list.is_some() => "Terminal",
            3 if app.console.ready() && loaded => {
                verify_browser();
                assert!(app.console.rows.is_empty());
                assert!(slot("Terminal").contains(target("New terminal")));
                assert!(slot("Changes").contains(target("Changed path 0")));
                for name in ["Chat", "Files", "Changes", "Browser", "Terminal"] {
                    assert!(slot(name).is_positive());
                }
                self.snapshot(ctx, "panels");
                ""
            }
            4 if self.output.join("panels.png").exists() => {
                self.hold_header(target("Move Browser"), true);
                ""
            }
            5 => {
                self.input
                    .push(Event::PointerMoved(slot("Changes").center()));
                ""
            }
            6 if app.drop_hint().is_some() => {
                assert!(!loaded);
                assert_eq!(app.drop_hint(), Some(slot("Changes")));
                self.expected_drop = app.drop_hint();
                self.snapshot(ctx, "drop-guide");
                ""
            }
            7 if self.output.join("drop-guide.png").exists() => {
                self.hold_header(slot("Changes").center(), false);
                ""
            }
            8 if loaded => {
                verify_browser();
                assert_eq!(self.expected_drop, Some(slot("Browser")));
                for name in ["Chat", "Files", "Changes", "Browser", "Terminal"] {
                    assert!(slot(name).is_positive());
                }
                assert!(slot("Chat").contains_rect(app.composer));
                "Hide right panel"
            }
            9 if app.pane_slot("Browser").is_none()
                && app.manager.targets.contains_key("Show right panel") =>
            {
                assert!(!loaded && app.console.open && app.files.open && app.files.changes.open);
                "Show right panel"
            }
            10 if loaded => {
                verify_browser();
                assert_eq!(self.expected_drop, Some(slot("Browser")));
                "Hide terminal"
            }
            11 if !app.console.open => "Hide changes",
            12 if !app.files.changes.open && loaded => {
                verify_browser();
                self.hold_header(target("Move Browser"), true);
                ""
            }
            13 => {
                self.input.push(Event::PointerMoved(
                    slot("Files").center_bottom() - vec2(0., 7.),
                ));
                ""
            }
            14 if app.drop_hint().is_some() => {
                self.expected_drop = app.drop_hint();
                assert!(self.expected_drop.unwrap().height() < slot("Files").height());
                self.hold_header(slot("Files").center_bottom() - vec2(0., 7.), false);
                ""
            }
            15 if loaded => {
                verify_browser();
                assert_eq!(self.expected_drop, Some(slot("Browser")));
                assert_eq!(slot("Files").bottom(), slot("Browser").top());
                self.snapshot(ctx, "panels-moved");
                ""
            }
            16 if self.output.join("panels-moved.png").exists() => {
                self.hold_header(target("Move Chat"), true);
                ""
            }
            17 => {
                self.input.push(Event::PointerMoved(
                    slot("Files").right_center() - vec2(7., 0.),
                ));
                ""
            }
            18 if app.drop_hint().is_some() => {
                self.input.push(Event::Key {
                    key: eframe::egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                });
                ""
            }
            19 if app.drop_hint().is_none() => {
                self.input.push(Event::Key {
                    key: eframe::egui::Key::Escape,
                    physical_key: None,
                    pressed: false,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                });
                self.hold_header(slot("Files").right_center() - vec2(7., 0.), false);
                ""
            }
            20 if loaded => {
                assert_eq!(self.expected_drop, Some(slot("Browser")));
                assert_eq!(slot("Files").bottom(), slot("Browser").top());
                verify_browser();
                self.wide_size = Some(ctx.content_rect().size());
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(510., 560.)));
                ""
            }
            21 if app.manager.targets.contains_key("Show Files") => "Show Files",
            22 if app.pane_slot("Files").is_some() && app.pane_slot("Chat").is_none() => {
                assert!(app.pane_slot("Browser").is_none() && !loaded);
                "Show Browser"
            }
            23 if loaded && app.pane_slot("Files").is_none() => {
                assert!(app.pane_slot("Chat").is_none());
                verify_browser();
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(self.wide_size.unwrap()));
                ""
            }
            24 if loaded && ctx.content_rect().size() == self.wide_size.unwrap() => {
                assert!(app.pane_slot("Chat").is_some());
                assert_eq!(self.expected_drop, Some(slot("Browser")));
                assert_eq!(slot("Files").bottom(), slot("Browser").top());
                verify_browser();
                "Hide files"
            }
            25 if !app.files.open && loaded => {
                verify_browser();
                return false;
            }
            _ => return true,
        };
        if !action.is_empty() {
            let pos = target(action);
            if self.target.replace(pos) != Some(pos) {
                return true;
            }
            self.target = None;
            self.click(pos);
        }
        self.answer_step += 1;
        eprintln!(
            "Native smoke step {} docking {}",
            self.step, self.answer_step
        );
        true
    }
}

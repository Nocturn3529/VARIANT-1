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
        if self.step == 14 {
            if !self.output.join("conversation.png").is_file() {
                return true;
            }
            match self.answer_step {
                0 => self.click(app.manager.targets["Browser"]),
                1 => {
                    let Some(target) = app.browser.detach_target else {
                        return true;
                    };
                    if self.target.replace(target) != Some(target) {
                        return true;
                    }
                    self.target = None;
                    self.click(target);
                }
                // Let the ordinary local fixture navigate the blank detached tab.
                _ => return app.window_count() != 1 || app.pane_slot("Browser").is_some(),
            }
            self.answer_step += 1;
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
            2 if loaded && app.browser.is_detached_view(&self.first) => "Chats and windows",
            3 if app.manager.targets.contains_key("Dock Browser window") => "Dock Browser window",
            // Selecting the project already revealed Files. A click here would close it.
            4 if loaded
                && app.window_count() == 0
                && app.files.open
                && app.pane_slot("Files").is_some() =>
            {
                ""
            }
            5 if app.files.open => "Review changes",
            6 if app.files.changes.list.is_some() => "Terminal",
            7 if app.console.ready() && loaded => {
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
            8 if self.output.join("panels.png").exists() => {
                self.hold_header(target("Move Browser"), true);
                ""
            }
            9 => {
                self.input
                    .push(Event::PointerMoved(slot("Changes").center()));
                ""
            }
            10 if app.drop_hint().is_some() => {
                assert!(!loaded);
                assert_eq!(app.drop_hint(), Some(slot("Changes")));
                self.expected_drop = app.drop_hint();
                self.snapshot(ctx, "drop-guide");
                ""
            }
            11 if self.output.join("drop-guide.png").exists() => {
                self.hold_header(slot("Changes").center(), false);
                ""
            }
            12 if loaded => {
                verify_browser();
                assert_eq!(self.expected_drop, Some(slot("Browser")));
                for name in ["Chat", "Files", "Changes", "Browser", "Terminal"] {
                    assert!(slot(name).is_positive());
                }
                assert!(slot("Chat").contains_rect(app.composer));
                "Hide right panel"
            }
            13 if app.pane_slot("Browser").is_none()
                && app.manager.targets.contains_key("Show right panel") =>
            {
                assert!(!loaded && app.console.open && app.files.open && app.files.changes.open);
                "Show right panel"
            }
            14 if loaded => "Detach Files panel",
            15 if app.pane_slot("Files").is_none() && app.window_count() == 1 => {
                assert!(app.manager.targets.contains_key("Pin Files"));
                "Detach Review panel"
            }
            16 if app.pane_slot("Changes").is_none() && app.window_count() == 2 => {
                assert!(app.manager.targets.contains_key("Pin Review"));
                "Detach Terminal panel"
            }
            17 if app.pane_slot("Terminal").is_none() && app.window_count() == 3 => {
                assert!(app.manager.targets.contains_key("Pin Terminal"));
                "Log monitor"
            }
            18 if app.window_count() == 4
                && app.manager.targets.contains_key("Pin Log monitor") =>
            {
                "Overview"
            }
            19 if app.manager.targets.contains_key("Pop out Overview") => "Pop out Overview",
            20 if app.window_count() == 5 && app.manager.targets.contains_key("Pin Overview") => {
                "Chats and windows"
            }
            21 if app.manager.targets.contains_key("Dock Log monitor window") => {
                if !self.output.join("panel-windows.png").is_file() {
                    if self.capture_ready() {
                        self.snapshot(ctx, "panel-windows");
                    }
                    return true;
                }
                "Dock Log monitor window"
            }
            22 if app.window_count() == 4
                && app.manager.targets.contains_key("Close Log monitor") =>
            {
                if !self.output.join("log-monitor.png").is_file() {
                    if self.capture_ready() {
                        self.snapshot(ctx, "log-monitor");
                    }
                    return true;
                }
                "Close Log monitor"
            }
            23 if loaded => "Chats and windows",
            24 if app.manager.targets.contains_key("Dock Overview window") => {
                "Dock Overview window"
            }
            25 if app.window_count() == 3 && app.manager.targets.contains_key("Close Overview") => {
                "Close Overview"
            }
            26 if loaded => "Chats and windows",
            27 if app.manager.targets.contains_key("Dock Terminal window") => {
                "Dock Terminal window"
            }
            28 if loaded && app.window_count() == 2 && app.pane_slot("Terminal").is_some() => {
                "Chats and windows"
            }
            29 if app.manager.targets.contains_key("Dock Review window") => "Dock Review window",
            30 if loaded && app.window_count() == 1 && app.pane_slot("Changes").is_some() => {
                "Chats and windows"
            }
            31 if app.manager.targets.contains_key("Dock Files window") => "Dock Files window",
            32 if loaded && app.window_count() == 0 && app.pane_slot("Files").is_some() => {
                verify_browser();
                assert_eq!(self.expected_drop, Some(slot("Browser")));
                "Hide terminal"
            }
            33 if !app.console.open => "Hide changes",
            34 if !app.files.changes.open && loaded => {
                verify_browser();
                self.hold_header(target("Move Browser"), true);
                ""
            }
            35 => {
                self.input.push(Event::PointerMoved(
                    slot("Files").center_bottom() - vec2(0., 7.),
                ));
                ""
            }
            36 if app.drop_hint().is_some() => {
                self.expected_drop = app.drop_hint();
                assert!(self.expected_drop.unwrap().height() < slot("Files").height());
                self.hold_header(slot("Files").center_bottom() - vec2(0., 7.), false);
                ""
            }
            37 if loaded => {
                verify_browser();
                assert_eq!(self.expected_drop, Some(slot("Browser")));
                assert_eq!(slot("Files").bottom(), slot("Browser").top());
                self.snapshot(ctx, "panels-moved");
                ""
            }
            38 if self.output.join("panels-moved.png").exists() => {
                self.hold_header(target("Move Chat"), true);
                ""
            }
            39 => {
                self.input.push(Event::PointerMoved(
                    slot("Files").right_center() - vec2(7., 0.),
                ));
                ""
            }
            40 if app.drop_hint().is_some() => {
                self.input.push(Event::Key {
                    key: eframe::egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                });
                ""
            }
            41 if app.drop_hint().is_none() => {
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
            42 if loaded => {
                assert_eq!(self.expected_drop, Some(slot("Browser")));
                assert_eq!(slot("Files").bottom(), slot("Browser").top());
                verify_browser();
                self.wide_size = Some(ctx.content_rect().size());
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(510., 560.)));
                ""
            }
            43 if app.manager.targets.contains_key("Show Files") => "Show Files",
            44 if app.pane_slot("Files").is_some() && app.pane_slot("Chat").is_none() => {
                assert!(app.pane_slot("Browser").is_none() && !loaded);
                "Show Browser"
            }
            45 if loaded && app.pane_slot("Files").is_none() => {
                assert!(app.pane_slot("Chat").is_none());
                verify_browser();
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(self.wide_size.unwrap()));
                ""
            }
            46 if loaded && ctx.content_rect().size() == self.wide_size.unwrap() => {
                assert!(app.pane_slot("Chat").is_some());
                assert_eq!(self.expected_drop, Some(slot("Browser")));
                assert_eq!(slot("Files").bottom(), slot("Browser").top());
                verify_browser();
                "Hide files"
            }
            47 if !app.files.open && loaded => {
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

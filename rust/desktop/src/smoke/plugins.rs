use super::*;

impl Smoke {
    pub(super) fn plugin_review(&mut self, app: &Desktop, ctx: &Context) {
        if !app.deck.ready() || !app.deck.catalog_loaded {
            return;
        }
        let root = self.fixture_root();
        let chat = app.deck.current().unwrap();
        assert!(chat.lines.is_empty() && chat.pending.is_none() && chat.draft.is_empty());
        assert!(app.deck.plugin_review && !app.trial_profile);
        let phase = app.settings.plugin_step();
        assert!(!matches!(phase, Some("unexpected" | "failed")));
        let target = match (self.step, self.answer_step) {
            (_, 0) => {
                assert!(phase.is_none());
                if self.step == 30 {
                    assert_eq!(
                        fs::read_to_string(root.join("setup-chat")).unwrap(),
                        app.deck.active
                    );
                } else {
                    fs::write(root.join("setup-chat"), &app.deck.active).unwrap();
                }
                "Settings"
            }
            (_, 1) if phase.is_none() => "Plugins",
            (0, 2) if phase == Some("installed") && self.capture_ready() => {
                self.snapshot(ctx, "plugins");
                ""
            }
            (0, 3) if root.join("plugins.png").exists() => "Review enable…",
            (0, 4) if phase == Some("enable") && self.capture_ready() => {
                self.snapshot(ctx, "plugin-enable");
                ""
            }
            (0, 5) if root.join("plugin-enable.png").exists() => "Back from plugin review",
            (0, 6) if phase == Some("declined") => "Refresh plugins",
            (0, 7) if phase == Some("installed") => "Inspect folder",
            (0, 8) if phase == Some("folder") && self.capture_ready() => {
                self.snapshot(ctx, "plugin-folder");
                ""
            }
            (0, 9) if root.join("plugin-folder.png").exists() => "Review install…",
            (0, 10) if phase == Some("install") && self.capture_ready() => {
                self.snapshot(ctx, "plugin-install");
                ""
            }
            (0, 11) if root.join("plugin-install.png").exists() => "Back from plugin review",
            (0, 12) if phase == Some("declined") => "Refresh plugins",
            (0, 13) | (30, 2) if phase == Some("installed") => "Close settings",
            (0, 14) | (30, 3) if !app.settings.open && phase.is_none() => {
                fs::write(root.join("ready"), b"plugin reviews declined").unwrap();
                self.step = 22;
                return;
            }
            _ => return,
        };
        if !target.is_empty() {
            let Some(&pos) = app.manager.targets.get(target) else {
                return;
            };
            if self.target.replace(pos) != Some(pos) {
                return;
            }
            self.target = None;
            self.click(pos);
        }
        self.answer_step += 1;
        eprintln!(
            "Native smoke step {} plugins {}",
            self.step, self.answer_step
        );
    }
}

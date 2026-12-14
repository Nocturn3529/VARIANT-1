use super::*;

impl Smoke {
    pub(super) fn managed_only(&mut self, app: &Desktop, ctx: &Context) {
        if !app.deck.ready() || !app.deck.catalog_loaded || !app.deck.managed_browser.ready() {
            return;
        }
        let root = self.fixture_root();
        let chat = app.deck.current().unwrap();
        assert!(chat.lines.is_empty() && chat.pending.is_none() && chat.draft.is_empty());
        assert!(!app.trial_profile);
        let phase = app.settings.managed_browser_step();
        assert_ne!(
            phase,
            Some("missing"),
            "The smoke check requires the managed headless browser payload."
        );
        assert_ne!(
            phase,
            Some("unexpected"),
            "Unexpected browser approval or state"
        );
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
            (_, 1) if app.settings.open && phase.is_none() => "Browser settings",
            (0, 2) if phase == Some("required") && self.capture_ready() => {
                self.snapshot(ctx, "managed-settings");
                ""
            }
            (0, 3) if root.join("managed-settings.png").exists() && phase == Some("required") => {
                "Review managed browser"
            }
            (0, 4) if phase == Some("review") && self.capture_ready() => {
                self.snapshot(ctx, "managed-review");
                ""
            }
            (0, 5) if root.join("managed-review.png").exists() && phase == Some("review") => {
                "Back from browser review"
            }
            (0, 6) if phase == Some("required") => "Refresh managed browser",
            (0, 7) | (30, 2) if phase == Some("required") => "Close settings",
            (0, 8) | (30, 3) if !app.settings.open && phase.is_none() => {
                fs::write(root.join("ready"), b"browser approval absent").unwrap();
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
            "Native smoke step {} browser {}",
            self.step, self.answer_step
        );
    }
}

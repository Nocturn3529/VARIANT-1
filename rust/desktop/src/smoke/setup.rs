use super::*;

impl Smoke {
    pub(super) fn setup(&mut self, app: &Desktop, ctx: &Context) {
        if !app.deck.ready() || !app.deck.catalog_loaded {
            return;
        }
        let chat = app.deck.current().unwrap();
        assert!(chat.pending.is_none() && chat.lines.is_empty() && chat.draft.is_empty());
        assert!(app.deck.setting.is_none());
        let ready = |label| app.manager.targets.contains_key(label);
        let target = match self.step {
            0 | 30 => {
                assert!(!app.settings.open && !app.menu && app.accounts.is_none());
                assert!(ready("Set up a model"));
                if self.step == 30 {
                    assert_eq!(
                        fs::read_to_string(self.output.join("setup-chat")).unwrap(),
                        app.deck.active
                    );
                    "Settings"
                } else {
                    fs::write(self.output.join("setup-chat"), &app.deck.active).unwrap();
                    self.snapshot(ctx, "setup-welcome");
                    ""
                }
            }
            1 if self.output.join("setup-welcome.png").exists() => "Set up a model",
            2 if ready("Open Accounts") => {
                assert!(app.accounts.is_none() && app.settings.local.is_none());
                "Open Accounts"
            }
            3 if ready("Credential access…") => "Get started",
            4 if app.accounts.is_none() && ready("Browse local models") => {
                if !self.capture_ready() {
                    return;
                }
                self.snapshot(ctx, "get-started");
                ""
            }
            5 if self.output.join("get-started.png").exists() => "Browse local models",
            6 if app
                .settings
                .local
                .as_ref()
                .is_some_and(|library| !library.busy()) =>
            {
                "Get started"
            }
            7 if app.settings.local.is_none() => "Open model picker",
            8 if app.menu && !app.settings.open && ready("Model setup") => "",
            9 if app.menu && ready("Model setup") => {
                self.snapshot(ctx, "empty-picker");
                ""
            }
            10 if self.output.join("empty-picker.png").exists() => "Model setup",
            11 if app.settings.open && !app.menu && ready("Open Accounts") => "Close settings",
            31 if app.settings.open => "Get started",
            32 if ready("Open Accounts") && app.accounts.is_none() => "Close settings",
            12 | 33 if !app.menu && !app.settings.open && ready("Set up a model") => {
                fs::write(self.output.join("ready"), b"no provider configured").unwrap();
                self.step = 22;
                return;
            }
            _ => return,
        };
        if !target.is_empty() {
            let Some(&pos) = app.manager.targets.get(target) else {
                return;
            };
            self.click(pos);
        }
        self.step += 1;
        eprintln!("Native smoke step {}", self.step);
    }
}
